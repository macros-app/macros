//! Terminal tab for the native Settings window.

use std::path::Path;

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div};

use crate::settings::{OptionValue, Settings};

use super::controls::{
    DropdownItem, Palette, dropdown, reset_button, section_card, setting_row, text_input,
};
use super::{
    DropdownId, FieldId, SettingsWindow, TextFieldState, apply_option_all_windows,
    reset_option_all_windows,
};

/// Detect installed shell executables on this machine for the Shell dropdown.
pub(super) fn detect_installed_shells() -> Vec<String> {
    let mut shells: Vec<String> = Vec::new();
    let mut push_unique = |path: &str| {
        let trimmed = path.trim();
        if !trimmed.is_empty() && !shells.iter().any(|s| s == trimmed) {
            shells.push(trimmed.to_string());
        }
    };

    #[cfg(unix)]
    {
        if let Ok(env_shell) = std::env::var("SHELL")
            && Path::new(env_shell.trim()).is_file()
        {
            push_unique(&env_shell);
        }
        if let Ok(contents) = std::fs::read_to_string("/etc/shells") {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if Path::new(line).is_file() {
                    push_unique(line);
                }
            }
        }
        for candidate in [
            "/opt/homebrew/bin/zsh",
            "/opt/homebrew/bin/bash",
            "/opt/homebrew/bin/fish",
            "/opt/homebrew/bin/nu",
            "/usr/local/bin/zsh",
            "/usr/local/bin/bash",
            "/usr/local/bin/fish",
            "/usr/local/bin/nu",
            "/usr/bin/fish",
            "/usr/bin/zsh",
            "/bin/zsh",
            "/bin/bash",
            "/bin/sh",
        ] {
            if Path::new(candidate).is_file() {
                push_unique(candidate);
            }
        }
    }

    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            push_unique(candidate);
        }
        if let Ok(comspec) = std::env::var("COMSPEC")
            && Path::new(comspec.trim()).is_file()
        {
            push_unique(&comspec);
        }
    }

    shells
}

/// Human-readable label for the empty (`""`) `terminal-shell` setting.
pub(super) fn default_shell_label() -> String {
    #[cfg(unix)]
    if let Ok(shell) = std::env::var("SHELL") {
        let trimmed = shell.trim();
        if !trimmed.is_empty() {
            return format!("System Default ({trimmed})");
        }
    }
    #[cfg(windows)]
    if let Ok(shell) = std::env::var("COMSPEC") {
        let trimmed = shell.trim();
        if !trimmed.is_empty() {
            return format!("System Default ({trimmed})");
        }
    }
    "System Default".to_string()
}

impl SettingsWindow {
    /// Sync idle terminal text-field buffers from the live [`Settings`] global.
    pub(super) fn load_terminal_field_buffers(&mut self, cx: &Context<Self>) {
        let settings = cx.global::<Settings>();
        let entries = [
            (
                FieldId::TerminalShell,
                settings.terminal_shell().to_string(),
            ),
            (FieldId::TerminalTerm, settings.terminal_term().to_string()),
            (
                FieldId::TerminalScrollback,
                settings.terminal_scrollback().to_string(),
            ),
            (
                FieldId::TerminalNotifyMinSeconds,
                settings.terminal_notify_min_seconds().to_string(),
            ),
            (
                FieldId::TerminalPassthroughKeys,
                settings.terminal_passthrough_keys().to_string(),
            ),
        ];
        for (id, val) in entries {
            if self.active_field.as_ref() != Some(&id) {
                self.fields.insert(id, TextFieldState::new(val));
            }
        }
    }

    fn terminal_field_reset_btn(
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
            move |this, cx| {
                this.active_field = None;
                reset_option_all_windows(key, cx);
                this.load_terminal_field_buffers(cx);
                cx.notify();
            },
            cx,
        ))
    }

    pub(super) fn render_terminal_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = cx.global::<Settings>();
        let shell = settings.terminal_shell().to_string();
        let login_shell = settings.terminal_login_shell();
        let shell_integration = settings.terminal_shell_integration();
        let cursor_style = settings.terminal_cursor_style().to_string();
        let bold_is_bright = settings.terminal_bold_is_bright();
        let prompt_gutter = settings.terminal_prompt_gutter();
        let clipboard_policy = settings.terminal_clipboard_policy().to_string();
        let split_action = settings.split_action_for(Some("term"));

        // --- Card 1: Shell & Environment -------------------------------------
        let default_label = default_shell_label();
        let mut shell_items = vec![DropdownItem {
            value: String::new(),
            label: default_label.clone(),
        }];
        for candidate in &self.installed_shells {
            shell_items.push(DropdownItem {
                value: candidate.clone(),
                label: candidate.clone(),
            });
        }
        if !shell.trim().is_empty() && !shell_items.iter().any(|item| item.value == shell.trim()) {
            shell_items.push(DropdownItem {
                value: shell.trim().to_string(),
                label: shell.trim().to_string(),
            });
        }
        let shell_label = if shell.trim().is_empty() {
            default_label.clone()
        } else {
            shell.trim().to_string()
        };

        let shell_row = setting_row(
            p,
            "Shell",
            "Shell executable launched for new terminals",
            self.is_overridden("terminal-shell", cx),
            self.terminal_field_reset_btn(p, "terminal-shell", cx),
            dropdown(
                self,
                p,
                DropdownId::TerminalShell,
                shell_label,
                shell_items,
                false,
                220.,
                |this, val, cx| {
                    apply_option_all_windows("terminal-shell", OptionValue::Str(val.clone()), cx);
                    this.fields
                        .insert(FieldId::TerminalShell, TextFieldState::new(val));
                    cx.notify();
                },
                cx,
            ),
        );

        let custom_shell_row = setting_row(
            p,
            "Custom Shell Path",
            "Optional executable path override (leave empty to use the system default shell)",
            self.is_overridden("terminal-shell", cx),
            None,
            text_input(
                self,
                p,
                FieldId::TerminalShell,
                default_label,
                Some(220.),
                cx,
            ),
        );

        let term_env_row = setting_row(
            p,
            "TERM Environment",
            "Value of the TERM variable exported to terminal programs",
            self.is_overridden("terminal-term", cx),
            self.terminal_field_reset_btn(p, "terminal-term", cx),
            text_input(
                self,
                p,
                FieldId::TerminalTerm,
                "xterm-256color",
                Some(180.),
                cx,
            ),
        );

        let shell_rows = vec![
            shell_row,
            custom_shell_row,
            self.bool_row(
                p,
                "terminal-login-shell",
                "Login Shell",
                "Start the shell as a login shell (-l on Unix) so profile scripts load",
                login_shell,
                cx,
            ),
            term_env_row,
            self.bool_row(
                p,
                "terminal-shell-integration",
                "Shell Integration",
                "Inject automatic zsh/bash/fish/pwsh/nu OSC 7, OSC 133, env, and helper hooks",
                shell_integration,
                cx,
            ),
            self.bool_row(
                p,
                "terminal-auto-editor",
                "Auto-Configure $EDITOR",
                "Point EDITOR, VISUAL, and GIT_EDITOR at `macros --client` inside embedded terminals",
                cx.global::<crate::settings::Settings>().terminal_auto_editor(),
                cx,
            ),
            self.bool_row(
                p,
                "terminal-click-to-move-cursor",
                "Click to Move Prompt Cursor",
                "Click inside the active shell prompt input (OSC 133;B) to move the shell cursor",
                cx.global::<crate::settings::Settings>().terminal_click_to_move_cursor(),
                cx,
            ),
        ];

        // --- Card 2: Display & Scrollback ------------------------------------
        let cursor_label = match cursor_style.trim().to_ascii_lowercase().as_str() {
            "bar" | "beam" => "Bar",
            "underline" => "Underline",
            _ => "Block",
        };
        let cursor_row = setting_row(
            p,
            "Cursor Style",
            "Default cursor shape inside embedded terminals (applies live)",
            self.is_overridden("terminal-cursor-style", cx),
            self.opt_reset_btn(p, "terminal-cursor-style", cx),
            dropdown(
                self,
                p,
                DropdownId::TerminalCursorStyle,
                cursor_label.to_string(),
                vec![
                    DropdownItem {
                        value: "block".into(),
                        label: "Block".into(),
                    },
                    DropdownItem {
                        value: "bar".into(),
                        label: "Bar".into(),
                    },
                    DropdownItem {
                        value: "underline".into(),
                        label: "Underline".into(),
                    },
                ],
                false,
                168.,
                |_, val, cx| {
                    apply_option_all_windows("terminal-cursor-style", OptionValue::Str(val), cx);
                },
                cx,
            ),
        );

        let scrollback_row = setting_row(
            p,
            "Scrollback Lines",
            "Maximum history lines kept per terminal (0 – 1,000,000; applies to new terminals)",
            self.is_overridden("terminal-scrollback", cx),
            self.terminal_field_reset_btn(p, "terminal-scrollback", cx),
            text_input(
                self,
                p,
                FieldId::TerminalScrollback,
                "10000",
                Some(120.),
                cx,
            ),
        );

        let display_rows = vec![
            cursor_row,
            scrollback_row,
            self.bool_row(
                p,
                "terminal-bold-is-bright",
                "Bold Is Bright",
                "Render bold ANSI colors 0–7 using their bright 8–15 palette variants",
                bold_is_bright,
                cx,
            ),
            self.bool_row(
                p,
                "terminal-prompt-gutter",
                "Prompt Status Gutter",
                "Show OSC 133 command exit-status markers in a narrow left gutter",
                prompt_gutter,
                cx,
            ),
        ];

        // --- Card 3: Interaction & Clipboard ---------------------------------
        let clipboard_label = match clipboard_policy.trim().to_ascii_lowercase().as_str() {
            "allow" => "Allow Read & Write",
            "deny" => "Deny",
            _ => "Write Only",
        };
        let clipboard_row = setting_row(
            p,
            "Clipboard Policy (OSC 52)",
            "Control whether terminal programs may copy from or read the system clipboard",
            self.is_overridden("terminal-clipboard-policy", cx),
            self.opt_reset_btn(p, "terminal-clipboard-policy", cx),
            dropdown(
                self,
                p,
                DropdownId::TerminalClipboardPolicy,
                clipboard_label.to_string(),
                vec![
                    DropdownItem {
                        value: "write-only".into(),
                        label: "Write Only".into(),
                    },
                    DropdownItem {
                        value: "allow".into(),
                        label: "Allow Read & Write".into(),
                    },
                    DropdownItem {
                        value: "deny".into(),
                        label: "Deny".into(),
                    },
                ],
                false,
                190.,
                |_, val, cx| {
                    apply_option_all_windows(
                        "terminal-clipboard-policy",
                        OptionValue::Str(val),
                        cx,
                    );
                },
                cx,
            ),
        );

        let passthrough_row = setting_row(
            p,
            "Passthrough Keys",
            "Space-separated chords handled by the editor instead of sent to the shell",
            self.is_overridden("terminal-passthrough-keys", cx),
            self.terminal_field_reset_btn(p, "terminal-passthrough-keys", cx),
            text_input(
                self,
                p,
                FieldId::TerminalPassthroughKeys,
                "alt-x alt-:",
                Some(220.),
                cx,
            ),
        );

        let split_label = match split_action.as_str() {
            "same" | "clone" => "Same Terminal",
            "new" | "empty" => "New Empty Buffer",
            "scratch" => "Scratch Buffer",
            _ => "New Terminal",
        };
        let split_row = setting_row(
            p,
            "Split Terminal Action",
            "What opens when clicking a terminal header's split icon",
            self.is_overridden("split-action:term", cx),
            self.opt_reset_btn(p, "split-action:term", cx),
            dropdown(
                self,
                p,
                DropdownId::TerminalSplitAction,
                split_label.to_string(),
                vec![
                    DropdownItem {
                        value: "term".into(),
                        label: "New Terminal".into(),
                    },
                    DropdownItem {
                        value: "same".into(),
                        label: "Same Terminal".into(),
                    },
                    DropdownItem {
                        value: "new".into(),
                        label: "New Empty Buffer".into(),
                    },
                    DropdownItem {
                        value: "scratch".into(),
                        label: "Scratch Buffer".into(),
                    },
                ],
                false,
                190.,
                |_, val, cx| {
                    apply_option_all_windows("split-action:term", OptionValue::Str(val), cx);
                },
                cx,
            ),
        );

        let notify_min_secs_row = setting_row(
            p,
            "Notification Min Duration (s)",
            "Minimum shell command or build duration before sending an OS notification (0 – 3,600; 0 = always)",
            self.is_overridden("terminal-notify-min-seconds", cx),
            self.terminal_field_reset_btn(p, "terminal-notify-min-seconds", cx),
            text_input(
                self,
                p,
                FieldId::TerminalNotifyMinSeconds,
                "10",
                Some(120.),
                cx,
            ),
        );

        let interaction_rows = vec![
            clipboard_row,
            passthrough_row,
            split_row,
            notify_min_secs_row,
        ];

        div()
            .flex()
            .flex_col()
            .child(section_card(p, "SHELL & ENVIRONMENT", shell_rows))
            .child(section_card(p, "DISPLAY & SCROLLBACK", display_rows))
            .child(section_card(p, "INTERACTION & CLIPBOARD", interaction_rows))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui::TestAppContext;

    use super::*;
    use crate::gui_settings::GuiSettingsState;
    use crate::settings_window::{SettingsTab, open_settings_window_tab};
    use crate::theme::Theme;

    #[test]
    fn detect_installed_shells_returns_unique_entries() {
        let shells = detect_installed_shells();
        let uniq: HashSet<&String> = shells.iter().collect();
        assert_eq!(uniq.len(), shells.len());
        #[cfg(unix)]
        assert!(!shells.is_empty(), "Unix should detect at least one shell");
    }

    #[gpui::test]
    fn terminal_tab_fields_commit_validate_and_reset(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let win = cx.add_window(|window, cx| {
            let mut view = SettingsWindow::new(window, cx);
            view.active_tab = SettingsTab::Terminal;
            view
        });

        win.update(cx, |view, _window, cx| {
            // Initial field buffers reflect built-in Settings defaults.
            assert_eq!(view.fields[&FieldId::TerminalShell].text, "");
            assert_eq!(view.fields[&FieldId::TerminalTerm].text, "xterm-256color");
            assert_eq!(view.fields[&FieldId::TerminalScrollback].text, "10000");
            assert_eq!(view.fields[&FieldId::TerminalNotifyMinSeconds].text, "10");
            assert_eq!(
                view.fields[&FieldId::TerminalPassthroughKeys].text,
                "alt-x alt-:"
            );

            // Commit a custom shell path.
            view.fields.insert(
                FieldId::TerminalShell,
                TextFieldState::new("/opt/homebrew/bin/fish"),
            );
            view.commit_field(FieldId::TerminalShell, cx);
            assert_eq!(
                cx.global::<Settings>().terminal_shell(),
                "/opt/homebrew/bin/fish"
            );

            // Commit custom TERM, scrollback, and passthrough keys.
            view.fields
                .insert(FieldId::TerminalTerm, TextFieldState::new("xterm-ghostty"));
            view.commit_field(FieldId::TerminalTerm, cx);
            assert_eq!(cx.global::<Settings>().terminal_term(), "xterm-ghostty");

            view.fields
                .insert(FieldId::TerminalScrollback, TextFieldState::new("25000"));
            view.commit_field(FieldId::TerminalScrollback, cx);
            assert_eq!(cx.global::<Settings>().terminal_scrollback(), 25_000);

            view.fields
                .insert(FieldId::TerminalNotifyMinSeconds, TextFieldState::new("30"));
            view.commit_field(FieldId::TerminalNotifyMinSeconds, cx);
            assert_eq!(cx.global::<Settings>().terminal_notify_min_seconds(), 30);

            // Out-of-range notification min duration reverts cleanly.
            view.fields.insert(
                FieldId::TerminalNotifyMinSeconds,
                TextFieldState::new("9999"),
            );
            view.commit_field(FieldId::TerminalNotifyMinSeconds, cx);
            assert_eq!(cx.global::<Settings>().terminal_notify_min_seconds(), 30);
            assert_eq!(view.fields[&FieldId::TerminalNotifyMinSeconds].text, "30");
            assert!(view.status_note.is_some());

            view.fields.insert(
                FieldId::TerminalPassthroughKeys,
                TextFieldState::new("alt-x alt-: ctrl-t"),
            );
            view.commit_field(FieldId::TerminalPassthroughKeys, cx);
            assert_eq!(
                cx.global::<Settings>().terminal_passthrough_keys(),
                "alt-x alt-: ctrl-t"
            );

            // Invalid scrollback reverts to current value and sets a status note.
            view.fields.insert(
                FieldId::TerminalScrollback,
                TextFieldState::new("not-a-number"),
            );
            view.commit_field(FieldId::TerminalScrollback, cx);
            assert_eq!(cx.global::<Settings>().terminal_scrollback(), 25_000);
            assert_eq!(view.fields[&FieldId::TerminalScrollback].text, "25000");
            assert!(view.status_note.is_some());

            // Out-of-range scrollback also reverts cleanly.
            view.fields
                .insert(FieldId::TerminalScrollback, TextFieldState::new("2000000"));
            view.commit_field(FieldId::TerminalScrollback, cx);
            assert_eq!(cx.global::<Settings>().terminal_scrollback(), 25_000);
            assert_eq!(view.fields[&FieldId::TerminalScrollback].text, "25000");

            // Resetting terminal-shell clears Settings and refreshes field buffer.
            reset_option_all_windows("terminal-shell", cx);
            view.load_terminal_field_buffers(cx);
            assert_eq!(cx.global::<Settings>().terminal_shell(), "");
            assert_eq!(view.fields[&FieldId::TerminalShell].text, "");
        })
        .unwrap();

        // Opening the singleton Settings window directly on Terminal tab works.
        cx.update(|cx| open_settings_window_tab(SettingsTab::Terminal, cx));

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }
}
