//! Cross-platform native application menus and action routing.
//!
//! One [`app_menus`] definition powers all three desktop platforms:
//! - On **macOS**, `cx.set_menus(app_menus())` installs the native OS menu bar.
//! - On **Windows** and **Linux**, `cx.set_menus(app_menus())` stores the same
//!   menu tree in GPUI so [`Workspace`](crate::workspace::Workspace) renders it
//!   as an in-window menu bar inside the custom title bar via `cx.get_menus()`.

use std::path::PathBuf;

use gpui::{App, KeyBinding, Menu, MenuItem, PathPromptOptions, WindowHandle, actions};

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
        InstallCli,
        OpenSettings,
        OpenLanguagesSettings,
        OpenPluginsSettings,
        OpenSecretsSettings,
        OpenInitScm,
        Quit,
        NewWindow,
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

/// Build the platform-idiomatic application menu tree.
///
/// - On **macOS**, installs the six-menu macOS layout (`Macros`, `File`,
///   `Edit`, `View`, `Window`, `Help`) in the native OS menu bar.
/// - On **Windows** and **Linux**, omits the macOS-only `Macros` top-level
///   menu, folds Preferences and Exit under `File`, moves About / Check for
///   Updates under `Help`, and uses native window terminology (`Maximize /
///   Restore`, `Exit`).
pub fn app_menus() -> Vec<Menu> {
    #[cfg(target_os = "macos")]
    {
        macos_app_menus()
    }
    #[cfg(not(target_os = "macos"))]
    {
        desktop_app_menus()
    }
}

/// Optional keyboard shortcut hint displayed right-aligned in the Windows /
/// Linux in-window application menus for actions with global bindings.
pub fn menu_action_shortcut(action: &dyn gpui::Action) -> Option<&'static str> {
    match action.name() {
        "macros::OpenSettings" => Some("Ctrl+,"),
        "macros::OpenCommandPalette" => Some("M-x"),
        _ => None,
    }
}

fn edit_menu() -> Menu {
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
    }
}

fn view_menu() -> Menu {
    Menu {
        name: "View".into(),
        items: vec![
            MenuItem::action("Zoom In", ZoomIn),
            MenuItem::action("Zoom Out", ZoomOut),
            MenuItem::action("Reset Zoom", ResetZoom),
            MenuItem::separator(),
            MenuItem::action("Toggle Full Screen", ToggleFullScreen),
        ],
        disabled: false,
    }
}

#[cfg(any(target_os = "macos", test))]
fn macos_app_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "Macros".into(),
            items: vec![
                MenuItem::action("About Macros", AboutMacros),
                MenuItem::action("Check for Updates…", CheckForUpdates),
                MenuItem::action("Install 'macros' Command in PATH…", InstallCli),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::action("Languages & LSP…", OpenLanguagesSettings),
                MenuItem::action("Plugins…", OpenPluginsSettings),
                MenuItem::action("Secrets…", OpenSecretsSettings),
                MenuItem::action("Open init.scm", OpenInitScm),
                MenuItem::separator(),
                MenuItem::action("Quit Macros", Quit),
            ],
            disabled: false,
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Window", NewWindow),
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
        edit_menu(),
        view_menu(),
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

#[cfg(any(not(target_os = "macos"), test))]
fn desktop_app_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Window", NewWindow),
                MenuItem::separator(),
                MenuItem::action("Open…", OpenFileDialog),
                MenuItem::separator(),
                MenuItem::action("Save", SaveFile),
                MenuItem::action("Save As…", SaveFileAs),
                MenuItem::action("Save All", SaveAllFiles),
                MenuItem::action("Revert Buffer", RevertFile),
                MenuItem::separator(),
                MenuItem::submenu(Menu {
                    name: "Preferences".into(),
                    items: vec![
                        MenuItem::action("Settings…", OpenSettings),
                        MenuItem::action("Languages & LSP…", OpenLanguagesSettings),
                        MenuItem::action("Plugins…", OpenPluginsSettings),
                        MenuItem::action("Secrets…", OpenSecretsSettings),
                        MenuItem::separator(),
                        MenuItem::action("Open init.scm", OpenInitScm),
                        MenuItem::separator(),
                        MenuItem::action("Install 'macros' Command in PATH", InstallCli),
                    ],
                    disabled: false,
                }),
                MenuItem::separator(),
                MenuItem::action("Close Split", CloseSplit),
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::action("Exit", Quit),
            ],
            disabled: false,
        },
        edit_menu(),
        view_menu(),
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
                MenuItem::action("Maximize / Restore", ZoomWindow),
            ],
            disabled: false,
        },
        Menu {
            name: "Help".into(),
            items: vec![
                MenuItem::action("Macros Tutorial", OpenTutorial),
                MenuItem::action("Command Palette", OpenCommandPalette),
                MenuItem::separator(),
                MenuItem::action("Messages (*Messages*)", OpenMessages),
                MenuItem::action("LSP Log (*lsp-log*)", OpenLspLog),
                MenuItem::action("Third-Party Licenses", OpenLicenses),
                MenuItem::separator(),
                MenuItem::action("Documentation (macros.dev)", OpenDocs),
                MenuItem::separator(),
                MenuItem::action("Check for Updates…", CheckForUpdates),
                MenuItem::action("About Macros", AboutMacros),
            ],
            disabled: false,
        },
    ]
}

/// Apply platform-specific adjustments to the installed native menu bar.
///
/// On macOS, AppKit automatically augments the `Edit` menu with Apple
/// Intelligence's **Writing Tools** submenu; this disables automatic insertion
/// (macOS 15.2+) and removes any Writing Tools item AppKit injects.
pub fn configure_native_menus() {
    #[cfg(target_os = "macos")]
    macos_native::disable_edit_writing_tools();
}

/// Returns `true` when an `NSMenuItem`'s metadata identifies it as macOS's
/// system-injected **Writing Tools** item or submenu.
#[cfg(any(target_os = "macos", test))]
fn is_writing_tools_descriptor(
    title: &str,
    identifier: Option<&str>,
    has_show_writing_tools_action: bool,
) -> bool {
    has_show_writing_tools_action
        || identifier.is_some_and(|id| id.contains("WritingTools"))
        || title == "Writing Tools"
}

/// Given `(is_hidden, is_separator)` for each item in a menu, return the
/// indices of leading, consecutive, or trailing visible separators that should
/// be removed after stripping items.
#[cfg(any(target_os = "macos", test))]
fn orphan_separator_indices(items: &[(bool, bool)]) -> Vec<usize> {
    let mut remove = Vec::new();
    let mut prev_was_separator = true;
    let mut last_visible_separator = None;

    for (idx, &(is_hidden, is_separator)) in items.iter().enumerate() {
        if is_hidden {
            continue;
        }
        if is_separator {
            if prev_was_separator {
                remove.push(idx);
            } else {
                prev_was_separator = true;
                last_visible_separator = Some(idx);
            }
        } else {
            prev_was_separator = false;
            last_visible_separator = None;
        }
    }

    if let Some(trailing) = last_visible_separator {
        remove.push(trailing);
    }
    remove
}

#[cfg(target_os = "macos")]
mod macos_native {
    use std::cell::RefCell;
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2_app_kit::{
        NSApplication, NSMenu, NSMenuDidAddItemNotification, NSMenuItem,
        NSUserInterfaceItemIdentification,
    };
    #[allow(deprecated)]
    use objc2_foundation::MainThreadMarker;
    use objc2_foundation::{
        NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue,
        NSSelectorFromString, NSString,
    };

    use super::{is_writing_tools_descriptor, orphan_separator_indices};

    thread_local! {
        // Keeps the active `NSMenuDidAddItemNotification` observer registered
        // for the lifetime of the Edit menu and unregisters any prior observer
        // if `configure_native_menus` is called again.
        static EDIT_MENU_OBSERVER_CLEANUP: RefCell<Option<Box<dyn FnOnce()>>> =
            const { RefCell::new(None) };
    }

    fn is_writing_tools_item(item: &NSMenuItem) -> bool {
        let show_wt_sel = NSSelectorFromString(&NSString::from_str("showWritingTools:"));
        let has_wt_action = item.action() == Some(show_wt_sel)
            || item.submenu().is_some_and(|sub| {
                sub.itemArray()
                    .iter()
                    .any(|child| child.action() == Some(show_wt_sel))
            });
        let title = item.title().to_string();
        let identifier = item.identifier().map(|id| id.to_string());
        is_writing_tools_descriptor(&title, identifier.as_deref(), has_wt_action)
    }

    pub(super) fn disable_automatic_writing_tools(menu: &NSMenu) {
        let set_auto_sel = NSSelectorFromString(&NSString::from_str(
            "setAutomaticallyInsertsWritingToolsItems:",
        ));
        if menu.respondsToSelector(set_auto_sel) {
            menu.setAutomaticallyInsertsWritingToolsItems(false);
        }
    }

    pub(super) fn strip_writing_tools_items(menu: &NSMenu) -> bool {
        let wt_items: Vec<_> = menu
            .itemArray()
            .into_iter()
            .filter(|item| is_writing_tools_item(item))
            .collect();
        if wt_items.is_empty() {
            return false;
        }
        for item in wt_items {
            menu.removeItem(&item);
        }

        let remaining = menu.itemArray();
        let flags: Vec<(bool, bool)> = remaining
            .iter()
            .map(|item| (item.isHidden(), item.isSeparatorItem()))
            .collect();
        for idx in orphan_separator_indices(&flags).into_iter().rev() {
            menu.removeItem(&remaining.objectAtIndex(idx));
        }
        true
    }

    fn with_edit_menu<R>(mtm: MainThreadMarker, f: impl FnOnce(&NSMenu) -> R) -> Option<R> {
        let app = NSApplication::sharedApplication(mtm);
        let main_menu = app.mainMenu()?;
        for item in main_menu.itemArray() {
            if let Some(submenu) = item.submenu()
                && (submenu.title().to_string() == "Edit" || item.title().to_string() == "Edit")
            {
                return Some(f(&submenu));
            }
        }
        None
    }

    pub fn disable_edit_writing_tools() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        with_edit_menu(mtm, |edit_menu| {
            disable_automatic_writing_tools(edit_menu);
            strip_writing_tools_items(edit_menu);

            let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                let found = with_edit_menu(mtm, |edit_menu| {
                    let mut any = false;
                    for item in edit_menu.itemArray() {
                        if is_writing_tools_item(&item) {
                            // Hide synchronously without mutating `itemArray`
                            // re-entrantly while AppKit is inserting items.
                            item.setHidden(true);
                            any = true;
                        }
                    }
                    any
                })
                .unwrap_or(false);

                if found {
                    let cleanup = RcBlock::new(|| {
                        if let Some(mtm) = MainThreadMarker::new() {
                            with_edit_menu(mtm, |edit_menu| {
                                strip_writing_tools_items(edit_menu);
                            });
                        }
                    });
                    // SAFETY: `cleanup` is a valid `RcBlock` retained by the
                    // main operation queue until it executes on the main thread.
                    unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&cleanup) };
                }
            });

            let center = NSNotificationCenter::defaultCenter();
            // SAFETY: `NSMenuDidAddItemNotification` is a valid AppKit
            // notification name, `edit_menu` is a live `NSMenu`, and `block`
            // is retained by the notification center until `removeObserver:`.
            let observer = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSMenuDidAddItemNotification),
                    Some(edit_menu.as_ref()),
                    None,
                    &block,
                )
            };

            EDIT_MENU_OBSERVER_CLEANUP.with(|slot| {
                let prev = slot.borrow_mut().replace(Box::new(move || {
                    // SAFETY: `observer` is the opaque token returned by
                    // `addObserverForName:object:queue:usingBlock:` above.
                    unsafe {
                        NSNotificationCenter::defaultCenter().removeObserver(observer.as_ref())
                    };
                }));
                if let Some(cleanup) = prev {
                    cleanup();
                }
            });
        });
    }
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
        KeyBinding::new("cmd-s", SaveFile, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-s", SaveFileAs, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseWindow, None),
        #[cfg(target_os = "windows")]
        KeyBinding::new("alt-f4", CloseWindow, None),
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
///
/// Deferred via [`App::defer`] because GPUI invokes global `on_action` handlers
/// while the active window is borrowed on the stack (`update_window_erased`);
/// calling `window.update` synchronously from inside an action handler fails
/// with `"window not found"`.
fn dispatch_editor_command(
    cx: &mut App,
    open_window: fn(&mut App, bool) -> WindowHandle<Workspace>,
    cmd: EditorCommand,
) {
    cx.defer(move |cx| {
        let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
        let _ = window.update(cx, |workspace, window, cx| {
            workspace
                .editor()
                .update(cx, |editor, cx| editor.run_menu_command(cmd, cx));
            window.activate();
        });
    });
}

/// Run a named Scheme command against the active workspace's editor.
///
/// Deferred via [`App::defer`] for the same window-on-stack reason as
/// [`dispatch_editor_command`].
fn dispatch_scheme_command(
    cx: &mut App,
    open_window: fn(&mut App, bool) -> WindowHandle<Workspace>,
    name: &'static str,
) {
    cx.defer(move |cx| {
        let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
        let _ = window.update(cx, |workspace, window, cx| {
            workspace
                .editor()
                .update(cx, |editor, cx| editor.run_scheme_command(name, cx));
            window.activate();
        });
    });
}

/// Register handlers for every action referenced by [`app_menus`].
///
/// Every handler that reads or updates a window defers that work with
/// [`App::defer`] so it runs after GPUI unwinds the active window's event/action
/// borrow frame and returns it to `cx.windows`.
pub fn register_menu_actions(
    cx: &mut App,
    open_window: fn(&mut App, bool) -> WindowHandle<Workspace>,
) {
    // --- Macros (App) ---
    cx.on_action::<AboutMacros>(|_, cx| {
        crate::about_window::open_about_window_async(cx);
    });
    cx.on_action::<CheckForUpdates>(move |_, cx| {
        cx.defer(move |cx| {
            let window = active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
            let _ = window.update(cx, |workspace, _window, cx| {
                workspace.check_for_updates_now(cx);
            });
        });
    });
    cx.on_action::<InstallCli>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::InstallCli);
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
        cx.defer(move |cx| {
            if active_workspace_window(cx).is_none() {
                open_window(cx, false);
            }
            open_init_scm_in_workspace(cx);
        });
    });
    cx.on_action::<Quit>(|_, cx| {
        cx.defer(|cx| {
            if let Some(window) = cx.active_window().and_then(|w| w.downcast::<Workspace>()) {
                let _ = window.update(cx, |workspace, _window, cx| workspace.confirm_quit(cx));
            } else {
                crate::workspace::begin_app_quit(false, cx);
                crate::workspace::continue_app_quit(cx);
            }
        });
    });

    // --- File ---
    cx.on_action::<NewWindow>(move |_, cx| {
        cx.defer(move |cx| {
            open_window(cx, false);
        });
    });
    cx.on_action::<OpenFileDialog>(move |_, cx| {
        cx.defer(move |cx| {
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
                    let window =
                        active_workspace_window(cx).unwrap_or_else(|| open_window(cx, false));
                    let _ = window.update(cx, |workspace, window, cx| {
                        workspace.visit_files(&paths, cx);
                        window.activate();
                    });
                });
            })
            .detach();
        });
    });
    cx.on_action::<SaveFile>(move |_, cx| {
        dispatch_editor_command(cx, open_window, EditorCommand::SaveBuffer);
    });
    cx.on_action::<SaveFileAs>(move |_, cx| {
        cx.defer(|cx| {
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
        cx.defer(|cx| {
            if let Some(window) = cx.active_window() {
                if let Some(ws) = window.downcast::<Workspace>() {
                    let _ = ws.update(cx, |workspace, window, cx| {
                        if workspace.should_close_window(cx) {
                            window.remove_window();
                        }
                    });
                } else if let Some(settings) =
                    window.downcast::<crate::settings_window::SettingsWindow>()
                {
                    let _ = settings.update(cx, |settings, window, cx| {
                        settings.blur_active_field(cx);
                        window.remove_window();
                    });
                } else {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            }
        });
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
    cx.on_action::<ToggleFullScreen>(|_, cx| {
        cx.defer(|cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, _| window.toggle_fullscreen());
            }
        });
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
        cx.defer(|cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, _| window.minimize_window());
            }
        });
    });
    cx.on_action::<ZoomWindow>(|_, cx| {
        cx.defer(|cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, _| window.zoom_window());
            }
        });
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
    fn macos_app_menus_contains_all_top_level_menus_and_key_items() {
        let menus = macos_app_menus();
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
        assert!(has_item("Macros", "Install 'macros' Command in PATH…"));
        assert!(has_item("Macros", "Settings…"));
        assert!(has_item("Macros", "Languages & LSP…"));
        assert!(has_item("Macros", "Plugins…"));
        assert!(has_item("Macros", "Secrets…"));
        assert!(has_item("Macros", "Quit Macros"));
        assert!(has_item("File", "New Window"));
        assert!(!has_item("File", "New Buffer"));
        assert!(has_item("File", "Open…"));
        assert!(has_item("File", "Save As…"));
        assert!(has_item("Edit", "Undo"));
        assert!(has_item("Edit", "Find…"));
        assert!(has_item("View", "Toggle Full Screen"));
        assert!(!has_item("View", "Toggle Mode Line Position"));
        assert!(!has_item("View", "Toggle Buffer Bevels"));
        assert!(!has_item("View", "Toggle Line Numbers"));
        assert!(!has_item("View", "Toggle Word Wrap"));
        assert!(has_item("Window", "Buffer Multiplexer…"));
        assert!(has_item("Help", "Third-Party Licenses"));

        // Ensure no macOS Services system submenu is included in any menu.
        for menu in &menus {
            for item in &menu.items {
                assert!(
                    !matches!(item, MenuItem::SystemMenu(_)),
                    "unexpected system submenu in {}",
                    menu.name
                );
            }
        }
    }

    #[test]
    fn desktop_app_menus_follow_windows_linux_conventions() {
        let menus = desktop_app_menus();
        let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(names, ["File", "Edit", "View", "Window", "Help"]);

        fn contains_label(items: &[MenuItem], label: &str) -> bool {
            items.iter().any(|item| match item {
                MenuItem::Action { name, .. } => name.as_ref() == label,
                MenuItem::Submenu(sub) => {
                    sub.name.as_ref() == label || contains_label(&sub.items, label)
                }
                _ => false,
            })
        }

        let has_item = |menu_name: &str, item_label: &str| {
            menus
                .iter()
                .find(|m| m.name.as_ref() == menu_name)
                .is_some_and(|m| contains_label(&m.items, item_label))
        };

        assert!(!has_item("File", "New Buffer"));
        assert!(has_item("File", "Preferences"));
        assert!(has_item("File", "Settings…"));
        assert!(has_item("File", "Languages & LSP…"));
        assert!(has_item("File", "Plugins…"));
        assert!(has_item("File", "Secrets…"));
        assert!(has_item("File", "Open init.scm"));
        assert!(has_item("File", "Install 'macros' Command in PATH"));
        assert!(has_item("File", "Exit"));
        assert!(has_item("View", "Toggle Full Screen"));
        assert!(!has_item("View", "Toggle Mode Line Position"));
        assert!(!has_item("View", "Toggle Buffer Bevels"));
        assert!(!has_item("View", "Toggle Line Numbers"));
        assert!(!has_item("View", "Toggle Word Wrap"));
        assert!(has_item("Window", "Maximize / Restore"));
        assert!(has_item("Help", "Command Palette"));
        assert!(has_item("Help", "Check for Updates…"));
        assert!(has_item("Help", "About Macros"));

        assert_eq!(menu_action_shortcut(&OpenSettings), Some("Ctrl+,"));
        assert_eq!(menu_action_shortcut(&OpenCommandPalette), Some("M-x"));
        assert_eq!(menu_action_shortcut(&SaveFile), None);
    }

    #[test]
    fn writing_tools_descriptor_matches_action_identifier_and_title() {
        assert!(is_writing_tools_descriptor("Outils d'écriture", None, true));
        assert!(is_writing_tools_descriptor(
            "Localized",
            Some("__NSTextViewContextSubmenuIdentifierWritingTools"),
            false
        ));
        assert!(is_writing_tools_descriptor("Writing Tools", None, false));

        assert!(!is_writing_tools_descriptor("Copy", Some("copy:"), false));
        assert!(!is_writing_tools_descriptor(
            "AutoFill",
            Some("_NSMenuItemAutoFillIdentifier"),
            false
        ));
        assert!(!is_writing_tools_descriptor(
            "Emoji & Symbols",
            Some("orderFrontCharacterPalette:"),
            false
        ));
    }

    #[test]
    fn orphan_separator_indices_collapses_leading_duplicate_and_trailing_separators() {
        // Leading, duplicate, and trailing separators are removed while valid
        // middle separators and hidden items are preserved.
        let items = [
            (false, true),  // 0: leading sep -> remove
            (false, false), // 1: Replace…
            (false, true),  // 2: sep -> keep
            (false, true),  // 3: duplicate sep -> remove
            (true, false),  // 4: hidden item (ignored)
            (false, false), // 5: AutoFill
            (false, true),  // 6: trailing sep -> remove
        ];
        assert_eq!(orphan_separator_indices(&items), vec![0, 3, 6]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_strip_writing_tools_removes_system_writing_tools_items() {
        use objc2_app_kit::{NSMenu, NSMenuItem};
        #[allow(deprecated)]
        use objc2_foundation::MainThreadMarker;
        use objc2_foundation::{NSObjectProtocol, NSSelectorFromString, NSString};

        let Some(mtm) = MainThreadMarker::new() else {
            // Rust's default parallel test runner executes tests on worker
            // threads; run with `--test-threads=1` to exercise live AppKit.
            return;
        };

        let edit_menu = NSMenu::new(mtm);
        edit_menu.setTitle(&NSString::from_str("Edit"));
        macos_native::disable_automatic_writing_tools(&edit_menu);
        let set_auto_sel = NSSelectorFromString(&NSString::from_str(
            "setAutomaticallyInsertsWritingToolsItems:",
        ));
        if edit_menu.respondsToSelector(set_auto_sel) {
            assert!(!edit_menu.automaticallyInsertsWritingToolsItems());
        }

        // SAFETY: `addItemWithTitle:action:keyEquivalent:` accepts valid
        // strings and a `None` selector.
        unsafe {
            edit_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Copy"),
                None,
                &NSString::from_str(""),
            );
        }
        edit_menu.addItem(&NSMenuItem::separatorItem(mtm));

        let wt_sel = NSSelectorFromString(&NSString::from_str("writingToolsItems"));
        let sample_wt_available = NSMenuItem::separatorItem(mtm)
            .class()
            .metaclass()
            .responds_to(wt_sel);
        if sample_wt_available {
            for item in NSMenuItem::writingToolsItems(mtm) {
                edit_menu.addItem(&item);
            }
        } else {
            // SAFETY: `showWritingTools:` is a valid selector and strings are live.
            unsafe {
                edit_menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str("Writing Tools"),
                    Some(NSSelectorFromString(&NSString::from_str(
                        "showWritingTools:",
                    ))),
                    &NSString::from_str(""),
                );
            }
        }

        assert!(macos_native::strip_writing_tools_items(&edit_menu));
        let titles: Vec<String> = edit_menu
            .itemArray()
            .iter()
            .map(|i| i.title().to_string())
            .collect();
        assert_eq!(titles, vec!["Copy"]);
    }

    fn open_test_workspace(cx: &mut App, _run_update_check: bool) -> WindowHandle<Workspace> {
        use gpui::AppContext as _;
        cx.open_window(gpui::WindowOptions::default(), |_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            cx.new(|cx| Workspace::new(editor, cx))
        })
        .expect("test workspace window should open")
    }

    #[gpui::test]
    fn menu_actions_and_shortcuts_work_while_workspace_window_is_on_stack(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        crate::editor::test_context(cx);
        cx.update(|cx| {
            bind_app_keys(cx);
            register_menu_actions(cx, open_test_workspace);
        });

        let ws1 = cx.add_window(|_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            Workspace::new(editor, cx)
        });
        let ws2 = cx.add_window(|_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            Workspace::new(editor, cx)
        });
        cx.run_until_parked();

        // Activate ws2, draw once so dispatch tree is populated, and close it
        // via Cmd-W (macOS) or CloseWindow action (all platforms).
        ws2.update(cx, |ws, window, cx| {
            ws.focus_editor(window, cx);
            window.activate();
            window.refresh();
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2);

        cx.update_window(ws2.into(), |_, window, cx| {
            #[cfg(target_os = "macos")]
            window.dispatch_keystroke(gpui::Keystroke::parse("cmd-w").unwrap(), cx);
            #[cfg(not(target_os = "macos"))]
            window.dispatch_action(Box::new(CloseWindow), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            1,
            "CloseWindow / Cmd-W should close the active secondary window"
        );

        // Activate ws1 and verify menu actions that update or read the active
        // window work without failing or panicking while ws1 is on the stack.
        ws1.update(cx, |ws, window, cx| {
            ws.focus_editor(window, cx);
            window.activate();
            window.refresh();
        })
        .unwrap();
        cx.run_until_parked();

        // Dispatch MenuFind from inside update_window (window on stack): must open isearch minibuffer.
        cx.update_window(ws1.into(), |_, window, cx| {
            window.dispatch_action(Box::new(MenuFind), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let has_find_mb = ws1
            .read_with(cx, |ws, cx| {
                ws.editor().read(cx).minibuffer_view().is_some()
            })
            .unwrap();
        assert!(
            has_find_mb,
            "MenuFind dispatched while window is on stack should open isearch minibuffer"
        );

        // Cancel isearch and verify SaveFileAs does not panic and ToggleFullScreen
        // actually toggles fullscreen when dispatched while ws1 is on the stack.
        let was_fullscreen = ws1
            .update(cx, |ws, window, cx| {
                ws.editor().update(cx, |ed, cx| {
                    ed.run_menu_command(EditorCommand::KeyboardQuit, cx);
                });
                window.is_fullscreen()
            })
            .unwrap();
        cx.update_window(ws1.into(), |_, window, cx| {
            #[cfg(target_os = "macos")]
            {
                window.dispatch_keystroke(gpui::Keystroke::parse("cmd-shift-s").unwrap(), cx);
                window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-cmd-f").unwrap(), cx);
            }
            #[cfg(not(target_os = "macos"))]
            {
                window.dispatch_action(Box::new(SaveFileAs), cx);
                window.dispatch_action(Box::new(ToggleFullScreen), cx);
            }
        })
        .unwrap();
        cx.run_until_parked();
        let now_fullscreen = ws1
            .update(cx, |_, window, _| window.is_fullscreen())
            .unwrap();
        assert_ne!(
            was_fullscreen, now_fullscreen,
            "ToggleFullScreen / Ctrl-Cmd-F should toggle fullscreen on the active window"
        );

        // Open a temp file, modify it, save via Cmd-S (macOS) / SaveFile action,
        // and verify the file on disk is updated and the buffer is clean.
        let tmp_dir =
            std::env::temp_dir().join(format!("macros-menu-shortcut-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let file_path = tmp_dir.join("sample.txt");
        std::fs::write(&file_path, "initial\n").unwrap();

        ws1.update(cx, |ws, _, cx| {
            ws.visit_files(std::slice::from_ref(&file_path), cx);
        })
        .unwrap();
        cx.run_until_parked();
        ws1.update(cx, |ws, _, cx| {
            ws.editor().update(cx, |ed, cx| {
                ed.run_menu_command(EditorCommand::Insert("!".into()), cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            ws1.read_with(cx, |ws, cx| ws.has_unsaved_buffers(cx))
                .unwrap(),
            "buffer should be modified before Save"
        );

        cx.update_window(ws1.into(), |_, window, cx| {
            #[cfg(target_os = "macos")]
            window.dispatch_keystroke(gpui::Keystroke::parse("cmd-s").unwrap(), cx);
            #[cfg(not(target_os = "macos"))]
            window.dispatch_action(Box::new(SaveFile), cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            !ws1.read_with(cx, |ws, cx| ws.has_unsaved_buffers(cx))
                .unwrap(),
            "SaveFile / Cmd-S should save the active buffer"
        );

        // Modify again and press Cmd-Q: must open the quit-save confirmation prompt
        // instead of silently failing while ws1 is on the stack.
        ws1.update(cx, |ws, _, cx| {
            ws.editor().update(cx, |ed, cx| {
                ed.run_menu_command(EditorCommand::Insert("?".into()), cx);
            });
        })
        .unwrap();
        cx.update_window(ws1.into(), |_, window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("cmd-q").unwrap(), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let quit_prompt = ws1
            .read_with(cx, |ws, cx| {
                ws.editor()
                    .read(cx)
                    .minibuffer_view()
                    .map(|mb| mb.prompt.to_string())
            })
            .unwrap();
        assert!(
            quit_prompt
                .as_deref()
                .is_some_and(|p| p.contains("Save modified buffers before quitting")),
            "Cmd-Q should trigger confirm_quit prompt, got: {quit_prompt:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
