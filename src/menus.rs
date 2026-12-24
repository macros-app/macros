//! Cross-platform native application menus and action routing.
//!
//! One [`app_menus`] definition powers all three desktop platforms:
//! - On **macOS**, `cx.set_menus(app_menus())` installs the native OS menu bar.
//! - On **Windows** and **Linux**, `cx.set_menus(app_menus())` stores the same
//!   menu tree in GPUI so [`Workspace`](crate::workspace::Workspace) renders it
//!   as an in-window menu bar inside the custom title bar via `cx.get_menus()`.

use std::path::PathBuf;

use gpui::{
    App, KeyBinding, Menu, MenuItem, PathPromptOptions, SystemMenuType, WindowHandle, actions,
};

use crate::script::EditorCommand;
use crate::settings_window::{
    SettingsTab, open_init_scm_in_workspace, open_settings_window_async,
    open_settings_window_tab_async,
};
use crate::workspace::Workspace;

actions!(
    macros,
    [
        AboutMacros,
        CheckForUpdates,
        OpenSettings,
        OpenLanguagesSettings,
        OpenPluginsSettings,
        OpenSecretsSettings,
        OpenInitScm,
        Quit,
        NewWindow,
        NewBuffer,
        OpenFileDialog,
        SaveFile,
        SaveFileAs,
        SaveAllFiles,
        RevertFile,
        CloseSplit,
        CloseWindow,
        MenuUndo,
        MenuRedo,
        MenuCut,
        MenuCopy,
        MenuPaste,
        MenuSelectAll,
        MenuFind,
        MenuReplace,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        ToggleBufferHeaderAction,
        ToggleBufferBevelAction,
        ToggleModeLineAction,
        ToggleLineNumbersAction,
        ToggleWordWrapAction,
        ToggleBufferDropdownAction,
        ToggleFullScreen,
        SplitRightAction,
        SplitDownAction,
        BalanceWindowsAction,
        CloseOtherSplits,
        OpenMultiplexerSettings,
        MinimizeWindow,
        ZoomWindow,
        OpenTutorial,
        OpenCommandPalette,
        OpenMessages,
        OpenLspLog,
        OpenLicenses,
        OpenDocs,
    ]
);

/// Build the application menu bar shared across macOS, Windows, and Linux.
///
/// macOS always displays the first menu as the bold application menu (replacing
/// its title with the bundle name). On Windows and Linux, the in-window title
/// bar renders the exact same menus from `cx.get_menus()`.
pub fn app_menus() -> Vec<Menu> {
    let mut app_items = vec![
        MenuItem::action("About Macros", AboutMacros),
        MenuItem::action("Check for Updates…", CheckForUpdates),
        MenuItem::separator(),
        MenuItem::action("Settings…", OpenSettings),
        MenuItem::action("Languages & LSP…", OpenLanguagesSettings),
        MenuItem::action("Plugins…", OpenPluginsSettings),
        MenuItem::action("Secrets…", OpenSecretsSettings),
        MenuItem::action("Open init.scm", OpenInitScm),
    ];
    if cfg!(target_os = "macos") {
        app_items.push(MenuItem::separator());
        app_items.push(MenuItem::os_submenu("Services", SystemMenuType::Services));
    }
    app_items.push(MenuItem::separator());
    app_items.push(MenuItem::action("Quit Macros", Quit));

    vec![
        Menu {
            name: "Macros".into(),
            items: app_items,
            disabled: false,
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Window", NewWindow),
                MenuItem::action("New Buffer", NewBuffer),
                MenuItem::separator(),
                MenuItem::action("Open…", OpenFileDialog),
                MenuItem::separator(),
                MenuItem::action("Save", SaveFile),
                MenuItem::action("Save As…", SaveFileAs),
                MenuItem::action("Save All", SaveAllFiles),
                MenuItem::action("Revert Buffer", RevertFile),
                MenuItem::separator(),
                MenuItem::action("Close Split", CloseSplit),
                MenuItem::action("Close Window", CloseWindow),
            ],
            disabled: false,
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Undo", MenuUndo),
                MenuItem::action("Redo", MenuRedo),
                MenuItem::separator(),
                MenuItem::action("Cut", MenuCut),
                MenuItem::action("Copy", MenuCopy),
                MenuItem::action("Paste", MenuPaste),
                MenuItem::action("Select All", MenuSelectAll),
                MenuItem::separator(),
                MenuItem::action("Find…", MenuFind),
                MenuItem::action("Replace…", MenuReplace),
            ],
            disabled: false,
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                MenuItem::action("Reset Zoom", ResetZoom),
                MenuItem::separator(),
                MenuItem::action("Toggle Buffer Header", ToggleBufferHeaderAction),
                MenuItem::action("Toggle Buffer Bevels", ToggleBufferBevelAction),
                MenuItem::action("Toggle Mode Line", ToggleModeLineAction),
                MenuItem::action("Toggle Line Numbers", ToggleLineNumbersAction),
                MenuItem::action("Toggle Word Wrap", ToggleWordWrapAction),
                MenuItem::action("Toggle Buffer Dropdown", ToggleBufferDropdownAction),
                MenuItem::separator(),
                MenuItem::action("Toggle Full Screen", ToggleFullScreen),
            ],
            disabled: false,
        },
        Menu {
            name: "Window".into(),
            items: vec![
                MenuItem::action("Split Right", SplitRightAction),
                MenuItem::action("Split Down", SplitDownAction),
                MenuItem::action("Balance Windows", BalanceWindowsAction),
                MenuItem::action("Close Other Splits", CloseOtherSplits),
                MenuItem::separator(),
                MenuItem::action("Buffer Multiplexer…", OpenMultiplexerSettings),
                MenuItem::separator(),
                MenuItem::action("Minimize", MinimizeWindow),
                MenuItem::action("Zoom", ZoomWindow),
            ],
            disabled: false,
        },
        Menu {
            name: "Help".into(),
            items: vec![
                MenuItem::action("Macros Tutorial", OpenTutorial),
                MenuItem::action("Command Palette (M-x)", OpenCommandPalette),
                MenuItem::separator(),
                MenuItem::action("Messages (*Messages*)", OpenMessages),
                MenuItem::action("LSP Log (*lsp-log*)", OpenLspLog),
                MenuItem::action("Third-Party Licenses", OpenLicenses),
                MenuItem::separator(),
                MenuItem::action("Documentation (macros.dev)", OpenDocs),
            ],
            disabled: false,
        },
    ]
}

/// Bind safe global app shortcuts (without clobbering Emacs/Evil/Helix `Ctrl-`
/// bindings on Windows and Linux).
pub fn bind_app_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-n", NewWindow, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-,", OpenSettings, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("cmd-q", Quit, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-o", OpenFileDialog, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-s", SaveFileAs, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-m", MinimizeWindow, None),
    ]);
}

/// Find the active [`Workspace`] window, falling back to the first open one.
fn active_workspace_window(cx: &App) -> Option<WindowHandle<Workspace>> {
    cx.active_window()
        .and_then(|w| w.downcast::<Workspace>())
        .or_else(|| cx.windows().iter().find_map(|w| w.downcast::<Workspace>()))
}

/// Run an [`EditorCommand`] against the active workspace's editor (opening a
/// window on macOS if none is open).
fn dispatch_editor_command(
    cx: &mut App,
    open_window: fn(&mut App, bool) -> WindowHandle<Workspace>,
    cmd: EditorCommand,
) {
    let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
    let _ = window.update(cx, |workspace, window, cx| {
        workspace
            .editor()
            .update(cx, |editor, cx| editor.run_menu_command(cmd, cx));
        window.activate();
    });
}

/// Run a named Scheme command against the active workspace's editor.
fn dispatch_scheme_command(
    cx: &mut App,
    open_window: fn(&mut App, bool) -> WindowHandle<Workspace>,
    name: &'static str,
) {
    let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
    let _ = window.update(cx, |workspace, window, cx| {
        workspace
            .editor()
            .update(cx, |editor, cx| editor.run_scheme_command(name, cx));
        window.activate();
    });
}

/// Register handlers for every action referenced by [`app_menus`].
pub fn register_menu_actions(
    cx: &mut App,
    open_window: fn(&mut App, bool) -> WindowHandle<Workspace>,
) {
    // --- Macros (App) ---
    cx.on_action::<AboutMacros>(|_, cx| {
        crate::about_window::open_about_window_async(cx);
    });
    cx.on_action::<CheckForUpdates>(move |_, cx| {
        let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
        let _ = window.update(cx, |workspace, _window, cx| {
            workspace.check_for_updates_now(cx);
        });
    });
    cx.on_action::<OpenSettings>(|_, cx| {
        open_settings_window_async(cx);
    });
    cx.on_action::<OpenLanguagesSettings>(|_, cx| {
        open_settings_window_tab_async(SettingsTab::Languages, cx);
    });
    cx.on_action::<OpenPluginsSettings>(|_, cx| {
        open_settings_window_tab_async(SettingsTab::Plugins, cx);
    });
    cx.on_action::<OpenSecretsSettings>(|_, cx| {
        open_settings_window_tab_async(SettingsTab::Secrets, cx);
    });
    cx.on_action::<OpenInitScm>(move |_, cx| {
        if active_workspace_window(cx).is_none() {
            open_window(cx, false);
        }
        open_init_scm_in_workspace(cx);
    });
    cx.on_action::<Quit>(|_, cx| {
        if let Some(window) = cx.active_window().and_then(|w| w.downcast::<Workspace>()) {
            let _ = window.update(cx, |workspace, _window, cx| workspace.confirm_quit(cx));
        } else {
            crate::workspace::begin_app_quit(false, cx);
            crate::workspace::continue_app_quit(cx);
        }
    });

    // --- File ---
    cx.on_action::<NewWindow>(move |_, cx| {
        open_window(cx, false);
    });
    cx.on_action::<NewBuffer>(move |_, cx| {
        let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
        let _ = window.update(cx, |workspace, window, cx| {
            workspace
                .editor()
                .update(cx, |editor, cx| editor.new_empty_buffer(cx));
            window.activate();
        });
    });
    cx.on_action::<OpenFileDialog>(move |_, cx| {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Open File or Folder".into()),
        });
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            cx.update(move |cx| {
                let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
                let _ = window.update(cx, |workspace, window, cx| {
                    workspace.visit_files(&paths, cx);
                    window.activate();
                });
            });
        })
        .detach();
    });
    cx.on_action::<SaveFile>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::SaveBuffer);
    });
    cx.on_action::<SaveFileAs>(move |_, cx| {
        let Some(window) = active_workspace_window(cx) else {
            return;
        };
        let dir_and_name: Option<(PathBuf, Option<String>)> = window
            .read_with(cx, |workspace, cx| {
                workspace.editor().read(cx).active_directory_and_name()
            })
            .ok();
        let Some((dir, suggested)) = dir_and_name else {
            return;
        };
        let rx = cx.prompt_for_new_path(&dir, suggested.as_deref());
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            cx.update(move |cx| {
                let _ = window.update(cx, |workspace, window, cx| {
                    workspace
                        .editor()
                        .update(cx, |editor, cx| editor.write_active_to_path(path, cx));
                    window.activate();
                });
            });
        })
        .detach();
    });
    cx.on_action::<SaveAllFiles>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::SaveSomeBuffers);
    });
    cx.on_action::<RevertFile>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::RevertBuffer);
    });
    cx.on_action::<CloseSplit>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::DeleteWindow);
    });
    cx.on_action::<CloseWindow>(|_, cx| {
        if let Some(window) = cx.active_window() {
            if let Some(ws) = window.downcast::<Workspace>() {
                let _ = ws.update(cx, |workspace, window, cx| {
                    if workspace.should_close_window(cx) {
                        window.remove_window();
                    }
                });
            } else {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        }
    });

    // --- Edit ---
    cx.on_action::<MenuUndo>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::Undo);
    });
    cx.on_action::<MenuRedo>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::Redo);
    });
    cx.on_action::<MenuCut>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ClipboardCut);
    });
    cx.on_action::<MenuCopy>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ClipboardCopy);
    });
    cx.on_action::<MenuPaste>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ClipboardPaste);
    });
    cx.on_action::<MenuSelectAll>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::MarkWholeBuffer);
    });
    cx.on_action::<MenuFind>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::IsearchForward);
    });
    cx.on_action::<MenuReplace>(move |_, cx| {
        dispatch_scheme_command(cx, open_window, "query-replace");
    });

    // --- View ---
    cx.on_action::<ZoomIn>(move |_, cx| {
        dispatch_scheme_command(cx, open_window, "global-text-scale-increase");
    });
    cx.on_action::<ZoomOut>(move |_, cx| {
        dispatch_scheme_command(cx, open_window, "global-text-scale-decrease");
    });
    cx.on_action::<ResetZoom>(move |_, cx| {
        dispatch_scheme_command(cx, open_window, "global-text-scale-reset");
    });
    cx.on_action::<ToggleBufferHeaderAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ToggleBufferHeader);
    });
    cx.on_action::<ToggleBufferBevelAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ToggleBufferBevel);
    });
    cx.on_action::<ToggleModeLineAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ToggleModeLine);
    });
    cx.on_action::<ToggleLineNumbersAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ToggleLineNumbers);
    });
    cx.on_action::<ToggleWordWrapAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ToggleWordWrap);
    });
    cx.on_action::<ToggleBufferDropdownAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ToggleBufferDropdown);
    });
    cx.on_action::<ToggleFullScreen>(|_, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.toggle_fullscreen());
        }
    });

    // --- Window ---
    cx.on_action::<SplitRightAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::SplitWindowRight);
    });
    cx.on_action::<SplitDownAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::SplitWindowBelow);
    });
    cx.on_action::<BalanceWindowsAction>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::BalanceWindows);
    });
    cx.on_action::<CloseOtherSplits>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::DeleteOtherWindows);
    });
    cx.on_action::<OpenMultiplexerSettings>(|_, cx| {
        open_settings_window_tab_async(SettingsTab::Multiplexer, cx);
    });
    cx.on_action::<MinimizeWindow>(|_, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.minimize_window());
        }
    });
    cx.on_action::<ZoomWindow>(|_, cx| {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.zoom_window());
        }
    });

    // --- Help ---
    cx.on_action::<OpenTutorial>(move |_, cx| {
        dispatch_scheme_command(cx, open_window, "help-with-tutorial");
    });
    cx.on_action::<OpenCommandPalette>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ExecuteExtendedCommand);
    });
    cx.on_action::<OpenMessages>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ListMessages);
    });
    cx.on_action::<OpenLspLog>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::ListLspLog);
    });
    cx.on_action::<OpenLicenses>(move |_, cx| {
        dispatch_scheme_command(cx, open_window, "licenses");
    });
    cx.on_action::<OpenDocs>(|_, cx| {
        cx.open_url("https://macros.dev/docs");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_menus_contains_all_top_level_menus_and_key_items() {
        let menus = app_menus();
        let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(names, ["Macros", "File", "Edit", "View", "Window", "Help"]);

        let has_item = |menu_name: &str, item_label: &str| {
            menus
                .iter()
                .find(|m| m.name.as_ref() == menu_name)
                .is_some_and(|m| {
                    m.items.iter().any(|item| match item {
                        MenuItem::Action { name, .. } => name.as_ref() == item_label,
                        _ => false,
                    })
                })
        };

        assert!(has_item("Macros", "About Macros"));
        assert!(has_item("Macros", "Check for Updates…"));
        assert!(has_item("Macros", "Settings…"));
        assert!(has_item("Macros", "Languages & LSP…"));
        assert!(has_item("Macros", "Plugins…"));
        assert!(has_item("Macros", "Secrets…"));
        assert!(has_item("Macros", "Quit Macros"));
        assert!(has_item("File", "New Window"));
        assert!(has_item("File", "Open…"));
        assert!(has_item("File", "Save As…"));
        assert!(has_item("Edit", "Undo"));
        assert!(has_item("Edit", "Find…"));
        assert!(has_item("View", "Toggle Buffer Bevels"));
        assert!(has_item("View", "Toggle Buffer Dropdown"));
        assert!(has_item("Window", "Buffer Multiplexer…"));
        assert!(has_item("Help", "Third-Party Licenses"));
    }
}
