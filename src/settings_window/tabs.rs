//! General, Appearance, and Editing tabs for the Settings OS window.

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div};

use crate::gui_settings::{EditingMode, GuiSettingsState, ThemeMode};
use crate::settings::{CompletionStyle, CursorStyle, OptionValue, Settings};

use super::controls::{
    DropdownItem, Palette, dropdown, number_stepper, reset_button, section_card, segmented_control,
    setting_row, toggle_switch,
};
use super::{
    DropdownId, SettingsWindow, apply_dark_theme_all_windows, apply_editing_mode_all_windows,
    apply_light_theme_all_windows, apply_option_all_windows, apply_theme_mode_all_windows,
    reset_dark_theme_all_windows, reset_editing_mode_all_windows, reset_light_theme_all_windows,
    reset_option_all_windows, reset_theme_mode_all_windows,
};

impl SettingsWindow {
    pub(super) fn is_overridden(&self, key: &str, cx: &Context<Self>) -> bool {
        cx.try_global::<GuiSettingsState>()
            .is_some_and(|s| s.is_option_overridden(key))
    }

    pub(super) fn is_modified(&self, key: &str, cx: &Context<Self>) -> bool {
        cx.try_global::<GuiSettingsState>()
            .is_some_and(|s| s.is_option_modified(key))
    }

    pub(super) fn opt_reset_btn(
        &self,
        p: &Palette,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.is_modified(key, cx) {
            return None;
        }
        Some(reset_button(
            p,
            format!("reset-{key}"),
            move |_, cx| reset_option_all_windows(key, cx),
            cx,
        ))
    }

    pub(super) fn bool_row(
        &self,
        p: &Palette,
        key: &'static str,
        label: &'static str,
        description: &'static str,
        value: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let overridden = self.is_overridden(key, cx);
        let reset = self.opt_reset_btn(p, key, cx);
        let toggle = toggle_switch(
            p,
            format!("toggle-{key}"),
            value,
            move |_, next, cx| {
                apply_option_all_windows(key, OptionValue::Bool(next), cx);
            },
            cx,
        );
        setting_row(p, label, description, overridden, reset, toggle)
    }

    pub(super) fn render_general_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = cx.global::<Settings>();
        let show_welcome_screen = settings.show_welcome_screen();
        let startup_buffer = settings.startup_buffer().to_string();
        let restore_last_opened_files = settings.restore_last_opened_files();
        let split_action = settings.split_action_for(None);
        let magit_display_mode = settings.magit_display_mode().to_string();
        let file_explorer_style = settings.file_explorer_style();
        let file_explorer_position = settings.file_explorer_position();
        let file_explorer_show_hidden = settings.file_explorer_show_hidden();
        let auto_update = settings.auto_update();
        let notify_on_finish = settings.notify_on_finish();
        let server = settings.server();
        let auto_revert = settings.auto_revert();

        let editing_mode = self.current_editing_mode(cx);
        let mode_overridden = cx
            .try_global::<GuiSettingsState>()
            .is_some_and(|s| s.is_editing_mode_overridden());
        let mode_modified = cx
            .try_global::<GuiSettingsState>()
            .is_some_and(|s| s.saved.editing_mode.is_some());
        let mode_reset = mode_modified.then(|| {
            reset_button(
                p,
                "reset-editing-mode",
                |_, cx| reset_editing_mode_all_windows(cx),
                cx,
            )
        });

        let editing_mode_row = setting_row(
            p,
            "Editing Mode",
            "Keybinding paradigm applied to all open windows (Emacs, Vim-style Evil, or Helix)",
            mode_overridden,
            mode_reset,
            dropdown(
                self,
                p,
                DropdownId::EditingMode,
                editing_mode.label().to_string(),
                EditingMode::ALL
                    .iter()
                    .map(|m| DropdownItem {
                        value: m.as_str().to_string(),
                        label: m.label().to_string(),
                    })
                    .collect(),
                false,
                168.,
                |_, val, cx| {
                    if let Some(mode) = EditingMode::parse(&val) {
                        apply_editing_mode_all_windows(mode, cx);
                    }
                },
                cx,
            ),
        );

        let show_welcome_row = self.bool_row(
            p,
            "show-welcome-screen",
            "Show Welcome Screen",
            "Show the welcome screen when launching with no files or restored session",
            show_welcome_screen,
            cx,
        );

        let startup_label = match startup_buffer.trim().to_ascii_lowercase().as_str() {
            "terminal" | "term" => "Terminal",
            "scratch" => "Scratch Buffer",
            "prose" | "writer" => "Writer",
            _ => "Empty Buffer",
        };
        let startup_row = setting_row(
            p,
            "Default Buffer",
            "Buffer type opened for new tabs, new buffers, and on startup when the welcome screen is off",
            self.is_overridden("startup-buffer", cx),
            self.opt_reset_btn(p, "startup-buffer", cx),
            dropdown(
                self,
                p,
                DropdownId::StartupBuffer,
                startup_label.to_string(),
                vec![
                    DropdownItem {
                        value: "empty".into(),
                        label: "Empty Buffer".into(),
                    },
                    DropdownItem {
                        value: "terminal".into(),
                        label: "Terminal".into(),
                    },
                    DropdownItem {
                        value: "prose".into(),
                        label: "Writer".into(),
                    },
                    DropdownItem {
                        value: "scratch".into(),
                        label: "Scratch Buffer".into(),
                    },
                ],
                false,
                168.,
                |_, val, cx| {
                    apply_option_all_windows("startup-buffer", OptionValue::Str(val), cx);
                },
                cx,
            ),
        );

        let restore_files_row = self.bool_row(
            p,
            "restore-last-opened-files",
            "Restore Last Opened Files",
            "Reopen previously opened files, terminals, and window layout on launch",
            restore_last_opened_files,
            cx,
        );

        let split_label = match split_action.as_str() {
            "same" | "clone" => "Same Buffer",
            "new" | "empty" => "New Empty Buffer",
            "prose" | "writer" => "Writer",
            "scratch" => "Scratch Buffer",
            _ => "Terminal",
        };
        let split_row = setting_row(
            p,
            "Split Pane Action",
            "What opens when clicking a buffer header's split icon",
            self.is_overridden("split-action", cx),
            self.opt_reset_btn(p, "split-action", cx),
            dropdown(
                self,
                p,
                DropdownId::SplitAction,
                split_label.to_string(),
                vec![
                    DropdownItem {
                        value: "term".into(),
                        label: "Terminal".into(),
                    },
                    DropdownItem {
                        value: "same".into(),
                        label: "Same Buffer".into(),
                    },
                    DropdownItem {
                        value: "new".into(),
                        label: "New Empty Buffer".into(),
                    },
                    DropdownItem {
                        value: "prose".into(),
                        label: "Writer".into(),
                    },
                    DropdownItem {
                        value: "scratch".into(),
                        label: "Scratch Buffer".into(),
                    },
                ],
                false,
                168.,
                |_, val, cx| {
                    apply_option_all_windows("split-action", OptionValue::Str(val), cx);
                },
                cx,
            ),
        );

        let magit_display_label = match magit_display_mode.trim().to_ascii_lowercase().as_str() {
            "split-below" => "New Split Below",
            "other-window" => "Other Panel",
            "same-window" => "Current Panel",
            _ => "New Split Right",
        };
        let magit_display_row = setting_row(
            p,
            "Magit Display",
            "Where Magit status opens when not already visible in the tab group",
            self.is_overridden("magit-display-mode", cx),
            self.opt_reset_btn(p, "magit-display-mode", cx),
            dropdown(
                self,
                p,
                DropdownId::MagitDisplayMode,
                magit_display_label.to_string(),
                vec![
                    DropdownItem {
                        value: "split-right".into(),
                        label: "New Split Right".into(),
                    },
                    DropdownItem {
                        value: "split-below".into(),
                        label: "New Split Below".into(),
                    },
                    DropdownItem {
                        value: "other-window".into(),
                        label: "Other Panel".into(),
                    },
                    DropdownItem {
                        value: "same-window".into(),
                        label: "Current Panel".into(),
                    },
                ],
                false,
                168.,
                |_, val, cx| {
                    apply_option_all_windows("magit-display-mode", OptionValue::Str(val), cx);
                },
                cx,
            ),
        );

        let services_rows = vec![
            self.bool_row(
                p,
                "notify-on-finish",
                "Desktop Notifications",
                "Send OS notification banners when background builds, long commands, or agents finish while Macros is unfocused",
                notify_on_finish,
                cx,
            ),
            self.bool_row(
                p,
                "auto-update",
                "Check for Updates",
                "Check for newer Macros releases daily on launch",
                auto_update,
                cx,
            ),
            self.bool_row(
                p,
                "server",
                "Edit Server",
                "Allow opening files in this instance via `macros --client`",
                server,
                cx,
            ),
            self.bool_row(
                p,
                "auto-revert",
                "Auto-Revert Files",
                "Automatically reload unmodified buffers when files change on disk",
                auto_revert,
                cx,
            ),
        ];

        let file_explorer_rows = vec![
            setting_row(
                p,
                "File Explorer",
                "Sidebar opened by Cmd+B / Cmd+Shift+E (dired-sidebar remains available via M-x dired-sidebar)",
                self.is_overridden("file-explorer", cx),
                self.opt_reset_btn(p, "file-explorer", cx),
                dropdown(
                    self,
                    p,
                    DropdownId::FileExplorerStyle,
                    match file_explorer_style {
                        crate::settings::FileExplorerStyle::Native => "Native File Tree".into(),
                        crate::settings::FileExplorerStyle::DiredSidebar => "Dired Sidebar".into(),
                    },
                    vec![
                        DropdownItem {
                            value: "native".into(),
                            label: "Native File Tree".into(),
                        },
                        DropdownItem {
                            value: "dired-sidebar".into(),
                            label: "Dired Sidebar".into(),
                        },
                    ],
                    false,
                    168.,
                    |_, val, cx| {
                        apply_option_all_windows("file-explorer", OptionValue::Str(val), cx);
                    },
                    cx,
                ),
            ),
            setting_row(
                p,
                "Sidebar Position",
                "Which side of the workspace the native file tree explorer docks to",
                self.is_overridden("file-explorer-position", cx),
                self.opt_reset_btn(p, "file-explorer-position", cx),
                dropdown(
                    self,
                    p,
                    DropdownId::FileExplorerPosition,
                    match file_explorer_position {
                        crate::settings::FileExplorerPosition::Left => "Left".into(),
                        crate::settings::FileExplorerPosition::Right => "Right".into(),
                    },
                    vec![
                        DropdownItem {
                            value: "left".into(),
                            label: "Left".into(),
                        },
                        DropdownItem {
                            value: "right".into(),
                            label: "Right".into(),
                        },
                    ],
                    false,
                    168.,
                    |_, val, cx| {
                        apply_option_all_windows(
                            "file-explorer-position",
                            OptionValue::Str(val),
                            cx,
                        );
                    },
                    cx,
                ),
            ),
            self.bool_row(
                p,
                "file-explorer-show-hidden",
                "Show Hidden Files",
                "Show dotfiles (such as .gitignore and .env) dimmed in the native file explorer",
                file_explorer_show_hidden,
                cx,
            ),
        ];

        div()
            .flex()
            .flex_col()
            .child(section_card(
                p,
                "WORKFLOW & STARTUP",
                vec![
                    editing_mode_row,
                    show_welcome_row,
                    startup_row,
                    restore_files_row,
                    split_row,
                    magit_display_row,
                ],
            ))
            .child(section_card(p, "FILE EXPLORER", file_explorer_rows))
            .child(section_card(p, "SYSTEM & SERVICES", services_rows))
            .into_any_element()
    }

    pub(super) fn render_appearance_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = cx.global::<Settings>();
        let liquid_glass = settings.liquid_glass();
        let title_bar_opacity = settings.title_bar_opacity();
        let font_family = settings.font_family().to_string();
        let font_size = settings.font_size();
        let line_height = settings.line_height();
        let cursor_style = settings.cursor_style();
        let cursor_width = settings.cursor_width();
        let cursor_blink = settings.cursor_blink();
        let line_numbers = settings.line_numbers_for(None);
        let scroll_bar = settings.scroll_bar();
        let mode_line_position = settings.mode_line_position();
        let menu_bar_style = settings.menu_bar_style();
        let buffer_bevel = settings.buffer_bevel();
        let hl_line = settings.hl_line_for(None);
        let magit_gutter = settings.magit_gutter();
        let diagnostics_gutter = settings.diagnostics_gutter();

        let theme_mode = self.current_theme_mode(cx);
        let dark_theme_name = self.current_dark_theme_name(cx);
        let light_theme_name = self.current_light_theme_name(cx);
        let theme_overridden = cx
            .try_global::<GuiSettingsState>()
            .is_some_and(|s| s.is_theme_overridden());
        let theme_mode_modified = cx
            .try_global::<GuiSettingsState>()
            .is_some_and(|s| s.saved.theme_mode.is_some());
        let dark_theme_modified = cx.try_global::<GuiSettingsState>().is_some_and(|s| {
            s.saved.dark_theme.is_some()
                || s.saved
                    .theme
                    .as_deref()
                    .is_some_and(|t| !crate::runtime::theme_is_light(t))
        });
        let light_theme_modified = cx.try_global::<GuiSettingsState>().is_some_and(|s| {
            s.saved.light_theme.is_some()
                || s.saved
                    .theme
                    .as_deref()
                    .is_some_and(crate::runtime::theme_is_light)
        });

        let theme_mode_reset = theme_mode_modified.then(|| {
            reset_button(
                p,
                "reset-theme-mode",
                |this, cx| reset_theme_mode_all_windows(this.window_appearance, cx),
                cx,
            )
        });

        let appearance_mode_row = setting_row(
            p,
            "Appearance Mode",
            "Follow your OS light/dark setting or lock to Light or Dark mode",
            theme_overridden,
            theme_mode_reset,
            segmented_control(
                p,
                "appearance-mode",
                theme_mode.as_str(),
                ThemeMode::ALL
                    .iter()
                    .map(|m| DropdownItem {
                        value: m.as_str().to_string(),
                        label: m.label().to_string(),
                    })
                    .collect(),
                |this, val, cx| {
                    if let Some(mode) = ThemeMode::parse(&val) {
                        apply_theme_mode_all_windows(mode, this.window_appearance, cx);
                    }
                },
                cx,
            ),
        );

        let all_theme_items = || -> Vec<DropdownItem> {
            crate::runtime::theme_names()
                .into_iter()
                .map(|n| DropdownItem {
                    value: n.clone(),
                    label: n,
                })
                .collect()
        };

        let mut theme_and_font_rows = vec![appearance_mode_row];

        match theme_mode {
            ThemeMode::System => {
                let dark_reset = dark_theme_modified.then(|| {
                    reset_button(
                        p,
                        "reset-dark-theme",
                        |this, cx| reset_dark_theme_all_windows(this.window_appearance, cx),
                        cx,
                    )
                });
                let light_reset = light_theme_modified.then(|| {
                    reset_button(
                        p,
                        "reset-light-theme",
                        |this, cx| reset_light_theme_all_windows(this.window_appearance, cx),
                        cx,
                    )
                });
                theme_and_font_rows.push(setting_row(
                    p,
                    "Dark Theme",
                    "Color theme used when your OS is in Dark mode",
                    theme_overridden,
                    dark_reset,
                    dropdown(
                        self,
                        p,
                        DropdownId::DarkTheme,
                        dark_theme_name,
                        all_theme_items(),
                        false,
                        180.,
                        |this, val, cx| {
                            apply_dark_theme_all_windows(val, this.window_appearance, cx)
                        },
                        cx,
                    ),
                ));
                theme_and_font_rows.push(setting_row(
                    p,
                    "Light Theme",
                    "Color theme used when your OS is in Light mode",
                    theme_overridden,
                    light_reset,
                    dropdown(
                        self,
                        p,
                        DropdownId::LightTheme,
                        light_theme_name,
                        all_theme_items(),
                        false,
                        180.,
                        |this, val, cx| {
                            apply_light_theme_all_windows(val, this.window_appearance, cx)
                        },
                        cx,
                    ),
                ));
            }
            ThemeMode::Dark => {
                let dark_reset = dark_theme_modified.then(|| {
                    reset_button(
                        p,
                        "reset-dark-theme",
                        |this, cx| reset_dark_theme_all_windows(this.window_appearance, cx),
                        cx,
                    )
                });
                theme_and_font_rows.push(setting_row(
                    p,
                    "Color Theme",
                    "Bundled color palette used in Dark mode",
                    theme_overridden,
                    dark_reset,
                    dropdown(
                        self,
                        p,
                        DropdownId::DarkTheme,
                        dark_theme_name,
                        all_theme_items(),
                        false,
                        180.,
                        |this, val, cx| {
                            apply_dark_theme_all_windows(val, this.window_appearance, cx)
                        },
                        cx,
                    ),
                ));
            }
            ThemeMode::Light => {
                let light_reset = light_theme_modified.then(|| {
                    reset_button(
                        p,
                        "reset-light-theme",
                        |this, cx| reset_light_theme_all_windows(this.window_appearance, cx),
                        cx,
                    )
                });
                theme_and_font_rows.push(setting_row(
                    p,
                    "Color Theme",
                    "Bundled color palette used in Light mode",
                    theme_overridden,
                    light_reset,
                    dropdown(
                        self,
                        p,
                        DropdownId::LightTheme,
                        light_theme_name,
                        all_theme_items(),
                        false,
                        180.,
                        |this, val, cx| {
                            apply_light_theme_all_windows(val, this.window_appearance, cx)
                        },
                        cx,
                    ),
                ));
            }
        }

        let font_family_row = setting_row(
            p,
            "Font Family",
            "Editor typeface (defaults to bundled Lilex; search any installed font)",
            self.is_overridden("font-family", cx),
            self.opt_reset_btn(p, "font-family", cx),
            dropdown(
                self,
                p,
                DropdownId::FontFamily,
                font_family,
                self.installed_fonts
                    .iter()
                    .map(|f| DropdownItem {
                        value: f.clone(),
                        label: f.clone(),
                    })
                    .collect(),
                true,
                210.,
                |_, val, cx| {
                    apply_option_all_windows("font-family", OptionValue::Str(val), cx);
                },
                cx,
            ),
        );

        let font_size_row = setting_row(
            p,
            "Font Size",
            "Editor text size in pixels",
            self.is_overridden("font-size", cx),
            self.opt_reset_btn(p, "font-size", cx),
            number_stepper(
                p,
                "font-size",
                format!("{} px", font_size.round() as i64),
                font_size > 6.0,
                font_size < 48.0,
                move |_, cx| {
                    let next = (font_size - 1.0).max(6.0);
                    apply_option_all_windows("font-size", OptionValue::Float(next as f64), cx);
                },
                move |_, cx| {
                    let next = (font_size + 1.0).min(48.0);
                    apply_option_all_windows("font-size", OptionValue::Float(next as f64), cx);
                },
                cx,
            ),
        );

        let line_height_row = setting_row(
            p,
            "Line Height",
            "Vertical line spacing in pixels",
            self.is_overridden("line-height", cx),
            self.opt_reset_btn(p, "line-height", cx),
            number_stepper(
                p,
                "line-height",
                format!("{} px", line_height.round() as i64),
                line_height > 8.0,
                line_height < 72.0,
                move |_, cx| {
                    let next = (line_height - 1.0).max(8.0);
                    apply_option_all_windows("line-height", OptionValue::Float(next as f64), cx);
                },
                move |_, cx| {
                    let next = (line_height + 1.0).min(72.0);
                    apply_option_all_windows("line-height", OptionValue::Float(next as f64), cx);
                },
                cx,
            ),
        );

        let cursor_label = match cursor_style {
            CursorStyle::Auto => "Auto (Block / Bar)",
            CursorStyle::Block => "Block",
            CursorStyle::Bar => "Bar",
        };
        let mut cursor_rows = vec![
            setting_row(
                p,
                "Cursor Style",
                "Auto shows a block in Normal/Visual and a bar in Insert",
                self.is_overridden("cursor-style", cx),
                self.opt_reset_btn(p, "cursor-style", cx),
                dropdown(
                    self,
                    p,
                    DropdownId::CursorStyle,
                    cursor_label.to_string(),
                    vec![
                        DropdownItem {
                            value: "auto".into(),
                            label: "Auto (Block / Bar)".into(),
                        },
                        DropdownItem {
                            value: "block".into(),
                            label: "Block".into(),
                        },
                        DropdownItem {
                            value: "bar".into(),
                            label: "Bar".into(),
                        },
                    ],
                    false,
                    180.,
                    |_, val, cx| {
                        apply_option_all_windows("cursor-style", OptionValue::Str(val), cx);
                    },
                    cx,
                ),
            ),
            self.bool_row(
                p,
                "cursor-blink",
                "Cursor Blink",
                "Blink the cursor while idle (disable for a steady cursor)",
                cursor_blink,
                cx,
            ),
        ];

        if cursor_style != CursorStyle::Block {
            cursor_rows.insert(
                1,
                setting_row(
                    p,
                    "Bar Cursor Width",
                    "Thickness of the bar cursor in pixels",
                    self.is_overridden("cursor-width", cx),
                    self.opt_reset_btn(p, "cursor-width", cx),
                    number_stepper(
                        p,
                        "cursor-width",
                        format!("{} px", cursor_width.round() as i64),
                        cursor_width > 1.0,
                        cursor_width < 8.0,
                        move |_, cx| {
                            let next = (cursor_width - 1.0).max(1.0);
                            apply_option_all_windows(
                                "cursor-width",
                                OptionValue::Float(next as f64),
                                cx,
                            );
                        },
                        move |_, cx| {
                            let next = (cursor_width + 1.0).min(8.0);
                            apply_option_all_windows(
                                "cursor-width",
                                OptionValue::Float(next as f64),
                                cx,
                            );
                        },
                        cx,
                    ),
                ),
            );
        }

        let mut chrome_rows = vec![
            self.bool_row(
                p,
                "line-numbers",
                "Line Numbers",
                "Show line numbers in the left gutter",
                line_numbers,
                cx,
            ),
            self.bool_row(
                p,
                "scroll-bar",
                "Scroll Bar",
                "Show a vertical scroll bar on each pane's right edge",
                scroll_bar,
                cx,
            ),
            setting_row(
                p,
                "Mode Line Position",
                "Show the status bar on each pane's top title bar or at the bottom of the frame",
                self.is_overridden("mode-line-position", cx),
                self.opt_reset_btn(p, "mode-line-position", cx),
                segmented_control(
                    p,
                    "mode-line-position",
                    mode_line_position.as_str(),
                    vec![
                        DropdownItem {
                            value: "top".into(),
                            label: "Top".into(),
                        },
                        DropdownItem {
                            value: "bottom".into(),
                            label: "Bottom".into(),
                        },
                    ],
                    |_, val, cx| {
                        apply_option_all_windows("mode-line-position", OptionValue::Str(val), cx);
                    },
                    cx,
                ),
            ),
        ];
        if !cfg!(target_os = "macos") {
            chrome_rows.push(setting_row(
                p,
                "Menu Bar",
                "Show a compact hamburger button in the title bar or a classic menu bar below it",
                self.is_overridden("menu-bar-style", cx),
                self.opt_reset_btn(p, "menu-bar-style", cx),
                segmented_control(
                    p,
                    "menu-bar-style",
                    menu_bar_style.as_str(),
                    vec![
                        DropdownItem {
                            value: "compact".into(),
                            label: "Compact".into(),
                        },
                        DropdownItem {
                            value: "classic".into(),
                            label: "Classic".into(),
                        },
                    ],
                    |_, val, cx| {
                        apply_option_all_windows("menu-bar-style", OptionValue::Str(val), cx);
                    },
                    cx,
                ),
            ));
        }
        chrome_rows.extend([
            self.bool_row(
                p,
                "buffer-bevel",
                "Buffer Bevels",
                "Frame buffer panes, Helm, and minibuffer panels as rounded, beveled cards over the window chrome",
                buffer_bevel,
                cx,
            ),
            self.bool_row(
                p,
                "hl-line",
                "Highlight Current Line",
                "Subtly tint the line containing the cursor",
                hl_line,
                cx,
            ),
            self.bool_row(
                p,
                "magit-gutter",
                "Git Diff Gutter",
                "Display added, modified, and deleted line markers in the gutter",
                magit_gutter,
                cx,
            ),
            self.bool_row(
                p,
                "diagnostics-gutter",
                "Diagnostics Gutter",
                "Show LSP error and warning markers in the gutter",
                diagnostics_gutter,
                cx,
            ),
        ]);

        let liquid_glass_row = self.bool_row(
            p,
            "liquid-glass",
            "Liquid Glass",
            "Translucent window chrome, frosted backdrop blur on floating overlays, and specular glass rims",
            liquid_glass,
            cx,
        );

        let dark_title_bar =
            crate::glass::is_dark(cx.global::<crate::theme::Theme>().title_bar_bg());
        let default_opacity = if liquid_glass {
            crate::glass::default_frame_alpha(dark_title_bar)
        } else {
            1.0
        };
        let effective_opacity = title_bar_opacity.unwrap_or(default_opacity);
        let opacity_label = if title_bar_opacity.is_some() {
            format!("{}%", (effective_opacity * 100.0).round() as i64)
        } else {
            format!("Auto ({}%)", (default_opacity * 100.0).round() as i64)
        };
        let title_bar_opacity_row = setting_row(
            p,
            "Title Bar Opacity",
            "Opacity of the title bar and outer window chrome (0%–100%, or Auto for platform default)",
            self.is_overridden("title-bar-opacity", cx),
            self.opt_reset_btn(p, "title-bar-opacity", cx),
            number_stepper(
                p,
                "title-bar-opacity",
                opacity_label,
                effective_opacity > 0.001,
                effective_opacity < 0.999,
                move |_, cx| {
                    let steps = effective_opacity * 20.0;
                    let snapped = steps.round();
                    let next_steps = if (steps - snapped).abs() < 1e-3 {
                        snapped - 1.0
                    } else {
                        steps.floor()
                    };
                    let next = (next_steps / 20.0).clamp(0.0, 1.0);
                    apply_option_all_windows(
                        "title-bar-opacity",
                        OptionValue::Float(next as f64),
                        cx,
                    );
                },
                move |_, cx| {
                    let steps = effective_opacity * 20.0;
                    let snapped = steps.round();
                    let next_steps = if (steps - snapped).abs() < 1e-3 {
                        snapped + 1.0
                    } else {
                        steps.ceil()
                    };
                    let next = (next_steps / 20.0).clamp(0.0, 1.0);
                    apply_option_all_windows(
                        "title-bar-opacity",
                        OptionValue::Float(next as f64),
                        cx,
                    );
                },
                cx,
            ),
        );

        theme_and_font_rows.extend([
            liquid_glass_row,
            title_bar_opacity_row,
            font_family_row,
            font_size_row,
            line_height_row,
        ]);

        div()
            .flex()
            .flex_col()
            .child(section_card(p, "THEME & FONT", theme_and_font_rows))
            .child(section_card(p, "CURSOR", cursor_rows))
            .child(section_card(p, "WINDOW CHROME & GUTTERS", chrome_rows))
            .into_any_element()
    }

    pub(super) fn render_editing_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = cx.global::<Settings>();
        let tab_width = settings.tab_width();
        let word_wrap = settings.word_wrap_for(None);
        let electric_indent = settings.electric_indent();
        let show_paren = settings.show_paren_for(Some("rust"));
        let completion_auto = settings.completion_auto();
        let completion_style = settings.completion_style();
        let completion_prefix = settings.completion_auto_prefix();
        let completion_max_rows = settings.completion_max_rows();
        let completion_detail = settings.completion_show_detail();
        let completion_kind = settings.completion_show_kind();
        let helm_fuzzy = settings.helm_fuzzy();
        let helm_height = settings.helm_height();
        let make_backups = settings.make_backup_files();
        let create_lockfiles = settings.create_lockfiles();

        let editing_rows = vec![
            setting_row(
                p,
                "Tab Width",
                "Spaces per indentation step",
                self.is_overridden("tab-width", cx),
                self.opt_reset_btn(p, "tab-width", cx),
                number_stepper(
                    p,
                    "tab-width",
                    tab_width.to_string(),
                    tab_width > 1,
                    tab_width < 16,
                    move |_, cx| {
                        apply_option_all_windows(
                            "tab-width",
                            OptionValue::Int((tab_width as i64 - 1).max(1)),
                            cx,
                        );
                    },
                    move |_, cx| {
                        apply_option_all_windows(
                            "tab-width",
                            OptionValue::Int((tab_width as i64 + 1).min(16)),
                            cx,
                        );
                    },
                    cx,
                ),
            ),
            self.bool_row(
                p,
                "word-wrap",
                "Word Wrap",
                "Soft-wrap long lines instead of truncating horizontally",
                word_wrap,
                cx,
            ),
            self.bool_row(
                p,
                "electric-indent",
                "Electric Indent",
                "Auto-indent on Enter and reindent on Tab",
                electric_indent,
                cx,
            ),
            self.bool_row(
                p,
                "show-paren",
                "Show Matching Brackets",
                "Highlight matching parentheses, brackets, and braces at point",
                show_paren,
                cx,
            ),
        ];

        let comp_style_label = match completion_style {
            CompletionStyle::Popup => "In-Buffer Popup",
            CompletionStyle::Minibuffer => "Minibuffer",
        };
        let completion_rows = vec![
            self.bool_row(
                p,
                "completion-auto",
                "Auto-Completion",
                "Show completion candidates automatically while typing",
                completion_auto,
                cx,
            ),
            setting_row(
                p,
                "Completion Style",
                "Where completion candidates appear",
                self.is_overridden("completion-style", cx),
                self.opt_reset_btn(p, "completion-style", cx),
                dropdown(
                    self,
                    p,
                    DropdownId::CompletionStyle,
                    comp_style_label.to_string(),
                    vec![
                        DropdownItem {
                            value: "popup".into(),
                            label: "In-Buffer Popup".into(),
                        },
                        DropdownItem {
                            value: "minibuffer".into(),
                            label: "Minibuffer".into(),
                        },
                    ],
                    false,
                    168.,
                    |_, val, cx| {
                        apply_option_all_windows("completion-style", OptionValue::Str(val), cx);
                    },
                    cx,
                ),
            ),
            setting_row(
                p,
                "Auto-Popup Prefix Length",
                "Minimum characters typed before opening auto-completion",
                self.is_overridden("completion-auto-prefix", cx),
                self.opt_reset_btn(p, "completion-auto-prefix", cx),
                number_stepper(
                    p,
                    "comp-prefix",
                    completion_prefix.to_string(),
                    completion_prefix > 0,
                    completion_prefix < 10,
                    move |_, cx| {
                        apply_option_all_windows(
                            "completion-auto-prefix",
                            OptionValue::Int((completion_prefix as i64 - 1).max(0)),
                            cx,
                        );
                    },
                    move |_, cx| {
                        apply_option_all_windows(
                            "completion-auto-prefix",
                            OptionValue::Int((completion_prefix as i64 + 1).min(10)),
                            cx,
                        );
                    },
                    cx,
                ),
            ),
            setting_row(
                p,
                "Max Popup Rows",
                "Maximum visible candidates in the completion popup",
                self.is_overridden("completion-max-rows", cx),
                self.opt_reset_btn(p, "completion-max-rows", cx),
                number_stepper(
                    p,
                    "comp-rows",
                    completion_max_rows.to_string(),
                    completion_max_rows > 3,
                    completion_max_rows < 30,
                    move |_, cx| {
                        apply_option_all_windows(
                            "completion-max-rows",
                            OptionValue::Int((completion_max_rows as i64 - 1).max(3)),
                            cx,
                        );
                    },
                    move |_, cx| {
                        apply_option_all_windows(
                            "completion-max-rows",
                            OptionValue::Int((completion_max_rows as i64 + 1).min(30)),
                            cx,
                        );
                    },
                    cx,
                ),
            ),
            self.bool_row(
                p,
                "completion-show-detail",
                "Show Completion Signatures",
                "Display type/signature details alongside candidates",
                completion_detail,
                cx,
            ),
            self.bool_row(
                p,
                "completion-show-kind",
                "Show Completion Kind Tags",
                "Display kind tags (fn, var, kw, …) in the popup",
                completion_kind,
                cx,
            ),
            self.bool_row(
                p,
                "helm-fuzzy",
                "Fuzzy Helm Matching",
                "Use fzf-style fuzzy matching in M-x and buffer/file pickers",
                helm_fuzzy,
                cx,
            ),
            setting_row(
                p,
                "Helm Panel Height",
                "Fraction of window height used by Helm selection panels",
                self.is_overridden("helm-height", cx),
                self.opt_reset_btn(p, "helm-height", cx),
                number_stepper(
                    p,
                    "helm-height",
                    format!("{}%", (helm_height * 100.0).round() as i64),
                    helm_height > 0.15,
                    helm_height < 0.90,
                    move |_, cx| {
                        let next = ((helm_height - 0.05) * 20.0).round() / 20.0;
                        apply_option_all_windows(
                            "helm-height",
                            OptionValue::Float(next.clamp(0.1, 0.95) as f64),
                            cx,
                        );
                    },
                    move |_, cx| {
                        let next = ((helm_height + 0.05) * 20.0).round() / 20.0;
                        apply_option_all_windows(
                            "helm-height",
                            OptionValue::Float(next.clamp(0.1, 0.95) as f64),
                            cx,
                        );
                    },
                    cx,
                ),
            ),
        ];

        let file_rows = vec![
            self.bool_row(
                p,
                "make-backup-files",
                "Create Backup Files",
                "Save backup copies (~) before overwriting files on disk",
                make_backups,
                cx,
            ),
            self.bool_row(
                p,
                "create-lockfiles",
                "Create Lockfiles",
                "Create .# lockfiles to guard against concurrent edits",
                create_lockfiles,
                cx,
            ),
        ];

        div()
            .flex()
            .flex_col()
            .child(section_card(p, "TEXT & INDENTATION", editing_rows))
            .child(section_card(p, "COMPLETION & PICKERS", completion_rows))
            .child(section_card(p, "FILES", file_rows))
            .into_any_element()
    }
}
