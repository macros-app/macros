//! Cross-window settings broadcast and persistence helpers for the Settings window.

use std::collections::HashMap;

use gpui::{App, WindowAppearance, prelude::*};

use crate::gui_settings::{
    EditingMode, GuiSettings, GuiSettingsState, SavedLspConfig, ThemeMode, is_dark_appearance,
};
use crate::multiplexer::config::{
    load_config as load_multiplexer_config, save_config as save_multiplexer_config,
};
use crate::multiplexer::multiplexer_state_dir;
use crate::plugins::{PluginRegistry, PluginSource, PluginStatus, SavedPlugin};
use crate::script::EditorCommand;
use crate::settings::{OptionValue, Settings};
use crate::theme::Theme;
use crate::workspace::{Workspace, workspace_windows};

use super::{live_editors, primary_multiplexer_editor};

/// Mutate the global [`GuiSettingsState`], persist `settings.json`, and return
/// the closure's value (or `None` if `GuiSettingsState` is not registered).
fn update_and_save_gui_settings<R>(
    cx: &mut App,
    f: impl FnOnce(&mut GuiSettingsState) -> R,
) -> Option<R> {
    if !cx.has_global::<GuiSettingsState>() {
        return None;
    }
    let mut to_save = None;
    let mut out = None;
    cx.update_global::<GuiSettingsState, _>(|state, _| {
        out = Some(f(state));
        to_save = Some(state.saved.clone());
    });
    if let Some(saved) = to_save {
        let _ = crate::gui_settings::save(&saved);
    }
    out
}

/// Set an editor option globally, persist it to `settings.json`, and sync every
/// open [`Workspace`] window.
pub(crate) fn apply_option_all_windows(key: &str, value: OptionValue, cx: &mut App) {
    apply_options_all_windows_except(&[(key, value)], None, cx);
}

/// Set one or more editor options globally, persist them to `settings.json` in
/// one write, sync every open [`Workspace`] window except `exclude` (avoiding
/// re-entrant borrows when invoked from inside an [`Editor`]), and refresh all
/// windows (including an open Settings window).
pub(crate) fn apply_options_all_windows_except(
    entries: &[(&str, OptionValue)],
    exclude: Option<gpui::EntityId>,
    cx: &mut App,
) {
    cx.update_global::<Settings, _>(|settings, _| {
        for (key, value) in entries {
            settings.set((*key).to_string(), value.clone());
        }
    });
    update_and_save_gui_settings(cx, |state| {
        for (key, value) in entries {
            state.saved.set_option(*key, value);
        }
    });
    for ed in live_editors(cx) {
        if Some(ed.entity_id()) == exclude {
            continue;
        }
        ed.update(cx, |ed, cx| {
            for (key, _) in entries {
                ed.sync_settings_from_global(Some(key), cx);
            }
        });
    }
    cx.refresh_windows();
}

/// Remove an option from `settings.json` and restore its built-in (or plugin)
/// default across all open [`Workspace`] windows.
pub(crate) fn reset_option_all_windows(key: &str, cx: &mut App) {
    reset_options_all_windows_except(&[key], None, cx);
}

/// Remove one or more options from `settings.json` and restore their built-in
/// (or plugin) defaults across all open [`Workspace`] windows except `exclude`,
/// refreshing all windows (including Settings).
pub(crate) fn reset_options_all_windows_except(
    keys: &[&str],
    exclude: Option<gpui::EntityId>,
    cx: &mut App,
) {
    let builtins: Vec<(&str, Option<OptionValue>)> = keys
        .iter()
        .map(|&key| {
            let val = cx
                .try_global::<GuiSettingsState>()
                .and_then(|s| s.builtin_options.get(key).cloned())
                .or_else(|| {
                    cx.try_global::<PluginRegistry>()
                        .and_then(|r| r.option_defaults.get(key).cloned())
                });
            (key, val)
        })
        .collect();
    cx.update_global::<Settings, _>(|settings, _| {
        for (key, builtin) in builtins {
            if let Some(val) = builtin {
                settings.set(key.to_string(), val);
            } else {
                settings.remove(key);
            }
        }
    });
    update_and_save_gui_settings(cx, |state| {
        for &key in keys {
            state.saved.remove_option(key);
        }
    });
    for ed in live_editors(cx) {
        if Some(ed.entity_id()) == exclude {
            continue;
        }
        ed.update(cx, |ed, cx| {
            for &key in keys {
                ed.sync_settings_from_global(Some(key), cx);
            }
        });
    }
    cx.refresh_windows();
}

pub(super) fn load_theme_across_editors(name: &str, cx: &mut App) {
    let editors = live_editors(cx);
    if let Some(first) = editors.first() {
        first.update(cx, |ed, cx| {
            ed.load_theme_blocking(name, cx);
        });
    }
    for ed in &editors {
        ed.update(cx, |_, cx| cx.notify());
    }
    cx.refresh_windows();
}

fn migrate_legacy_theme(saved: &mut GuiSettings) {
    if let Some(legacy) = saved.theme.take() {
        if crate::runtime::theme_is_light(&legacy) {
            saved.light_theme.get_or_insert(legacy);
        } else {
            saved.dark_theme.get_or_insert(legacy);
        }
    }
}

/// Switch the color theme across all open windows and persist it to
/// `settings.json`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_theme_all_windows(name: String, cx: &mut App) {
    load_theme_across_editors(&name, cx);
    update_and_save_gui_settings(cx, |state| {
        state.saved.theme = Some(name);
    });
}

/// Switch the appearance mode (`System` / `Light` / `Dark`), persist it to
/// `settings.json`, and apply the resolved theme across all open windows.
pub(crate) fn apply_theme_mode_all_windows(
    mode: ThemeMode,
    appearance: WindowAppearance,
    cx: &mut App,
) {
    let system_is_dark = is_dark_appearance(appearance);
    let target_theme = update_and_save_gui_settings(cx, |state| {
        migrate_legacy_theme(&mut state.saved);
        state.saved.theme_mode = Some(mode);
        state.resolve_theme(system_is_dark).to_string()
    })
    .unwrap_or_else(|| {
        match mode {
            ThemeMode::Light => crate::gui_settings::DEFAULT_LIGHT_THEME,
            ThemeMode::Dark => crate::gui_settings::DEFAULT_DARK_THEME,
            ThemeMode::System if system_is_dark => crate::gui_settings::DEFAULT_DARK_THEME,
            ThemeMode::System => crate::gui_settings::DEFAULT_LIGHT_THEME,
        }
        .to_string()
    });
    load_theme_across_editors(&target_theme, cx);
}

/// Reset appearance mode back to the built-in default and apply the resolved theme.
pub(crate) fn reset_theme_mode_all_windows(appearance: WindowAppearance, cx: &mut App) {
    let system_is_dark = is_dark_appearance(appearance);
    let target_theme = update_and_save_gui_settings(cx, |state| {
        state.saved.theme_mode = None;
        state.resolve_theme(system_is_dark).to_string()
    })
    .unwrap_or_else(|| crate::gui_settings::DEFAULT_DARK_THEME.to_string());
    load_theme_across_editors(&target_theme, cx);
}

fn apply_variant_theme_all_windows(
    is_light: bool,
    name: String,
    appearance: WindowAppearance,
    cx: &mut App,
) {
    let system_is_dark = is_dark_appearance(appearance);
    let target_mode = if is_light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    let should_load = update_and_save_gui_settings(cx, |state| {
        if state
            .saved
            .theme
            .as_deref()
            .is_some_and(|t| crate::runtime::theme_is_light(t) == is_light)
        {
            state.saved.theme = None;
        }
        if is_light {
            state.saved.light_theme = Some(name.clone());
        } else {
            state.saved.dark_theme = Some(name.clone());
        }
        match state.saved.theme_mode {
            Some(ThemeMode::System) => is_light != system_is_dark,
            Some(m) => m == target_mode,
            None => {
                if state.effective_theme_mode() != target_mode {
                    state.saved.theme_mode = Some(target_mode);
                }
                true
            }
        }
    })
    .unwrap_or(true);
    if should_load {
        load_theme_across_editors(&name, cx);
    } else {
        cx.refresh_windows();
    }
}

fn reset_variant_theme_all_windows(is_light: bool, appearance: WindowAppearance, cx: &mut App) {
    let system_is_dark = is_dark_appearance(appearance);
    let target_mode = if is_light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    let target_theme = update_and_save_gui_settings(cx, |state| {
        let had_legacy = state
            .saved
            .theme
            .as_deref()
            .is_some_and(|t| crate::runtime::theme_is_light(t) == is_light);
        if is_light {
            state.saved.light_theme = None;
        } else {
            state.saved.dark_theme = None;
        }
        if had_legacy {
            state.saved.theme = None;
        }
        let active_uses_variant = match state.effective_theme_mode() {
            ThemeMode::System => is_light != system_is_dark,
            m => m == target_mode,
        };
        (had_legacy || active_uses_variant).then(|| state.resolve_theme(system_is_dark).to_string())
    })
    .flatten();
    if let Some(name) = target_theme {
        load_theme_across_editors(&name, cx);
    } else {
        cx.refresh_windows();
    }
}

/// Set the Dark-mode theme in `settings.json` and load it live if Dark mode is
/// currently active (locked to Dark or System mode while OS is Dark).
pub(crate) fn apply_dark_theme_all_windows(
    name: String,
    appearance: WindowAppearance,
    cx: &mut App,
) {
    apply_variant_theme_all_windows(false, name, appearance, cx);
}

/// Reset the Dark-mode theme to its built-in default.
pub(crate) fn reset_dark_theme_all_windows(appearance: WindowAppearance, cx: &mut App) {
    reset_variant_theme_all_windows(false, appearance, cx);
}

/// Set the Light-mode theme in `settings.json` and load it live if Light mode is
/// currently active (locked to Light or System mode while OS is Light).
pub(crate) fn apply_light_theme_all_windows(
    name: String,
    appearance: WindowAppearance,
    cx: &mut App,
) {
    apply_variant_theme_all_windows(true, name, appearance, cx);
}

/// Reset the Light-mode theme to its built-in default.
pub(crate) fn reset_light_theme_all_windows(appearance: WindowAppearance, cx: &mut App) {
    reset_variant_theme_all_windows(true, appearance, cx);
}

/// Respond to an OS light/dark appearance change: when `Appearance Mode` is
/// [`ThemeMode::System`] (and `init.scm` hasn't overridden the theme), switch
/// all open windows to the configured dark or light theme.
pub(crate) fn sync_system_theme_all_windows(appearance: WindowAppearance, cx: &mut App) {
    let Some(state) = cx.try_global::<GuiSettingsState>() else {
        return;
    };
    if state.is_theme_overridden() || state.effective_theme_mode() != ThemeMode::System {
        return;
    }
    let target = state
        .resolve_theme(is_dark_appearance(appearance))
        .to_string();
    if cx
        .try_global::<Theme>()
        .and_then(|t| t.active_name())
        .is_some_and(|active| active == target)
    {
        return;
    }
    load_theme_across_editors(&target, cx);
}

/// Switch editing mode (Emacs / Evil / Helix) across every open [`Workspace`]
/// window and persist it to `settings.json`.
pub(crate) fn apply_editing_mode_all_windows(mode: EditingMode, cx: &mut App) {
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.set_editing_mode(mode, true, cx));
    }
    update_and_save_gui_settings(cx, |state| {
        state.saved.editing_mode = Some(mode);
    });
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
    update_and_save_gui_settings(cx, |state| {
        state.saved.editing_mode = None;
    });
    cx.refresh_windows();
}

/// Clear saved GUI preferences (`settings.json` options, theme, editing mode,
/// and LSP overrides) and restore built-in / plugin defaults across all open
/// windows while preserving the user's installed plugins list.
pub(crate) fn reset_all_gui_settings(cx: &mut App) {
    let (builtin_options, builtin_theme, saved_option_keys, saved_lsp_langs) = cx
        .try_global::<GuiSettingsState>()
        .map(|s| {
            (
                s.builtin_options.clone(),
                s.builtin_theme_name().to_string(),
                s.saved.options.keys().cloned().collect::<Vec<_>>(),
                s.saved.lsp_languages.keys().cloned().collect::<Vec<_>>(),
            )
        })
        .unwrap_or_else(|| {
            (
                HashMap::new(),
                "macros-dark".to_string(),
                Vec::new(),
                Vec::new(),
            )
        });
    let plugin_defaults = cx
        .try_global::<PluginRegistry>()
        .map(|r| r.option_defaults.clone())
        .unwrap_or_default();

    cx.update_global::<Settings, _>(|settings, _| {
        for key in crate::settings::KNOWN_OPTIONS {
            if let Some(val) = builtin_options.get(*key) {
                settings.set((*key).to_string(), val.clone());
            } else {
                settings.remove(key);
            }
        }
        for key in &saved_option_keys {
            if crate::settings::KNOWN_OPTIONS.contains(&key.as_str()) {
                continue;
            }
            if let Some(val) = builtin_options
                .get(key)
                .or_else(|| plugin_defaults.get(key))
            {
                settings.set(key.clone(), val.clone());
            } else {
                settings.remove(key);
            }
        }
    });

    update_and_save_gui_settings(cx, |state| {
        let preserved_plugins = std::mem::take(&mut state.saved.plugins);
        state.saved = GuiSettings {
            plugins: preserved_plugins,
            ..GuiSettings::default()
        };
    });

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
            for lang in &saved_lsp_langs {
                let default_cfg = crate::lsp_catalog::default_config_for(lang);
                ed.apply_lsp_config(lang, &default_cfg, cx);
            }
        });
    }
    cx.refresh_windows();
}

fn open_in_workspace(
    cx: &mut App,
    action: impl FnOnce(&mut Workspace, &mut gpui::Context<Workspace>) + 'static,
) {
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            if let Some(win) = workspace_windows(cx).into_iter().next() {
                let _ = win.update(cx, |ws, window, cx| {
                    action(ws, cx);
                    window.activate();
                });
            }
        });
    })
    .detach();
}

/// Open (or create) `init.scm` in the frontmost Workspace window and bring that
/// window forward.
pub(crate) fn open_init_scm_in_workspace(cx: &mut App) {
    open_in_workspace(cx, |ws, cx| {
        ws.editor().update(cx, |ed, cx| ed.open_init_scm(cx));
    });
}

/// Dispatch an [`EditorCommand`] on the primary Multiplexer editor.
pub(crate) fn dispatch_multiplexer_command(cmd: EditorCommand, cx: &mut App) {
    if let Some(ed) = primary_multiplexer_editor(cx) {
        ed.update(cx, |ed, cx| ed.run_editor_command(cmd, cx));
    } else {
        // No workspace window open: still allow config/token mutations directly.
        let state_dir = multiplexer_state_dir();
        match cmd {
            EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                key,
                value,
            }) => {
                let mut cfg = load_multiplexer_config(&state_dir);
                if cfg.apply_field(&key, &value).is_ok() {
                    let _ = save_multiplexer_config(&state_dir, &cfg);
                }
            }
            EditorCommand::Multiplexer(crate::script::MultiplexerCmd::HostRevokeToken(id)) => {
                let _ = crate::multiplexer::tokens::revoke_paired_token(&state_dir, &id);
            }
            _ => {}
        }
    }
    cx.refresh_windows();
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
    open_in_workspace(cx, |ws, cx| {
        ws.editor().update(cx, |ed, cx| {
            ed.run_editor_command(EditorCommand::Lsp(crate::script::LspCmd::ListLog), cx)
        });
    });
}

pub(crate) fn open_mcp_info_in_workspace(cx: &mut App) {
    open_in_workspace(cx, |ws, cx| {
        ws.editor().update(cx, |ed, cx| {
            ed.run_editor_command(EditorCommand::McpServerInfo, cx)
        });
    });
}

/// Persist one language's LSP config to `settings.json` and apply it live
/// across all open editors.
pub(crate) fn apply_lsp_all_windows(lang: &str, cfg: SavedLspConfig, cx: &mut App) {
    update_and_save_gui_settings(cx, |state| {
        state
            .saved
            .lsp_languages
            .insert(lang.to_string(), cfg.clone());
    });
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.apply_lsp_config(lang, &cfg, cx));
    }
    cx.refresh_windows();
}

/// Remove a language's LSP override from `settings.json` and restore catalog
/// defaults across all open editors.
pub(crate) fn reset_lsp_all_windows(lang: &str, cx: &mut App) {
    update_and_save_gui_settings(cx, |state| {
        state.saved.lsp_languages.remove(lang);
    });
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
    update_and_save_gui_settings(cx, |state| {
        state.saved.plugins = plugins;
    });
    cx.refresh_windows();
}

/// Load a plugin into every open editor window.
pub(crate) fn load_plugin_all_windows(plugin: &SavedPlugin, cx: &mut App) -> Result<(), String> {
    let mut first_err: Option<String> = None;
    let editors = live_editors(cx);
    if editors.is_empty() {
        let dir = crate::plugins::plugin_dir(plugin);
        let manifest = crate::plugins::load_manifest(&dir, &plugin.id);
        if plugin.enabled && dir.is_dir() {
            let _ = crate::plugins::register_manifest_icons(&plugin.id, &dir, &manifest);
        }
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
    let target = update_and_save_gui_settings(cx, |state| {
        state
            .saved
            .plugins
            .iter_mut()
            .find(|p| p.id == id)
            .map(|p| {
                p.enabled = enabled;
                p.clone()
            })
    })
    .flatten();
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
        let manifest = cx
            .try_global::<PluginRegistry>()
            .and_then(|r| r.manifests.get(id).cloned());
        if let Some(manifest) = manifest {
            crate::plugins::unregister_manifest_icons(id, &manifest);
        }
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
    let removed = update_and_save_gui_settings(cx, |state| {
        state
            .saved
            .plugins
            .iter()
            .position(|p| p.id == id)
            .map(|pos| state.saved.plugins.remove(pos))
    })
    .flatten();
    let Some(plugin) = removed else {
        return format!("Plugin \"{id}\" not found");
    };
    if matches!(plugin.source, PluginSource::Git { .. })
        && let Err(err) = crate::plugins::remove_git_plugin_dir(&plugin.id)
    {
        return format!("Removed \"{id}\" from settings, but failed to delete folder: {err}");
    }
    if cx.has_global::<PluginRegistry>() {
        let mut removed_manifest = None;
        cx.update_global::<PluginRegistry, _>(|reg, _| {
            reg.statuses.remove(id);
            removed_manifest = reg.manifests.remove(id);
        });
        if let Some(manifest) = removed_manifest {
            crate::plugins::unregister_manifest_icons(id, &manifest);
        }
    }
    cx.refresh_windows();
    format!("Removed plugin \"{id}\" (restart Macros to fully unload if it was active)")
}
