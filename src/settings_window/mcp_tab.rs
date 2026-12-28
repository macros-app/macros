//! MCP tab for the native Settings window: built-in Model Context Protocol
//! server controls and one-click install/uninstall toggles for AI CLI tools.

use gpui::{AnyElement, ColorExt, Context, SharedString, div, prelude::*, px};

use crate::mcp::clients::{self, McpClient, McpClientInstallStatus, McpClientState, McpEndpoint};
use crate::settings::{OptionValue, Settings};

use super::controls::{
    ButtonStyle, Palette, action_button, number_stepper, section_card, setting_row, toggle_switch,
};
use super::{
    SettingsWindow, StatusNote, apply_option_all_windows, live_editors, open_mcp_info_in_workspace,
};

impl SettingsWindow {
    /// Current MCP server endpoint (port + configured or already-generated token)
    /// for passive client inspection without creating a new token file on disk.
    pub(super) fn current_mcp_endpoint(&self, cx: &Context<Self>) -> McpEndpoint {
        let settings = cx.global::<Settings>();
        let port = settings.mcp_server_port();
        let token = settings
            .mcp_server_token()
            .map(str::to_string)
            .or_else(crate::mcp::read_existing_token);
        McpEndpoint::for_port(port, token)
    }

    /// Resolve the active MCP endpoint URL + token, generating and persisting
    /// `<config_dir>/mcp-token` on first use when `mcp-server-token` is unset.
    fn resolve_mcp_credentials(&self, cx: &Context<Self>) -> Result<(String, String), String> {
        let settings = cx.global::<Settings>();
        let url = crate::mcp::endpoint_url(settings.mcp_server_port());
        let token = match settings.mcp_server_token() {
            Some(tok) => tok.to_string(),
            None => crate::mcp::load_or_create_token()?,
        };
        Ok((url, token))
    }

    /// Live listening URL of the MCP server across open editor windows, if any.
    fn active_mcp_listening_url(&self, cx: &Context<Self>) -> Option<String> {
        live_editors(cx)
            .into_iter()
            .find_map(|ed| ed.read(cx).mcp_server_listening_url())
    }

    /// Scan PATH for AI CLI binaries and inspect every client's global MCP
    /// config on a background thread.
    pub(super) fn trigger_mcp_client_scan(&mut self, cx: &mut Context<Self>) {
        if self.mcp_scanning {
            return;
        }
        self.mcp_scanning = true;
        let endpoint = self.current_mcp_endpoint(cx);
        cx.spawn(async move |this, cx| {
            let states = cx
                .background_executor()
                .spawn(async move { clients::scan_all_clients(&endpoint) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.mcp_client_states = states;
                view.mcp_scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Re-inspect client global configs synchronously (preserving cached PATH
    /// detections) after a toggle or port/token change.
    pub(super) fn refresh_mcp_client_statuses(&mut self, cx: &Context<Self>) {
        let endpoint = self.current_mcp_endpoint(cx);
        clients::refresh_client_statuses(&mut self.mcp_client_states, &endpoint);
    }

    fn toggle_mcp_client(&mut self, client: McpClient, install: bool, cx: &mut Context<Self>) {
        if install {
            match self
                .resolve_mcp_credentials(cx)
                .and_then(|(url, token)| client.install(&url, &token))
            {
                Ok(_) => {
                    self.refresh_mcp_client_statuses(cx);
                    self.status_note = Some(StatusNote::Info(
                        format!(
                            "Installed Macros MCP in {} ({})",
                            client.display_name(),
                            client.display_config_path()
                        )
                        .into(),
                    ));
                }
                Err(e) => {
                    self.refresh_mcp_client_statuses(cx);
                    self.status_note = Some(StatusNote::Info(
                        format!("Failed to install in {}: {e}", client.display_name()).into(),
                    ));
                }
            }
        } else {
            match client.uninstall() {
                Ok(_) => {
                    self.refresh_mcp_client_statuses(cx);
                    self.status_note = Some(StatusNote::Info(
                        format!("Removed Macros MCP from {}", client.display_name()).into(),
                    ));
                }
                Err(e) => {
                    self.refresh_mcp_client_statuses(cx);
                    self.status_note = Some(StatusNote::Info(
                        format!("Failed to remove from {}: {e}", client.display_name()).into(),
                    ));
                }
            }
        }
        cx.notify();
    }

    fn sync_outdated_mcp_clients(&mut self, cx: &mut Context<Self>) {
        let outdated: Vec<McpClient> = self
            .mcp_client_states
            .iter()
            .filter(|s| s.status == McpClientInstallStatus::Outdated)
            .map(|s| s.client)
            .collect();
        if outdated.is_empty() {
            return;
        }
        let (url, token) = match self.resolve_mcp_credentials(cx) {
            Ok(creds) => creds,
            Err(e) => {
                self.status_note = Some(StatusNote::Info(
                    format!("Failed to load MCP token: {e}").into(),
                ));
                cx.notify();
                return;
            }
        };
        let mut updated = 0usize;
        let mut errors = Vec::new();
        for client in outdated {
            match client.install(&url, &token) {
                Ok(_) => updated += 1,
                Err(e) => errors.push(format!("{}: {e}", client.display_name())),
            }
        }
        self.refresh_mcp_client_statuses(cx);
        self.status_note = Some(StatusNote::Info(if errors.is_empty() {
            format!("Synced Macros MCP config in {updated} client(s)").into()
        } else {
            format!("Synced {updated}; errors: {}", errors.join("; ")).into()
        }));
        cx.notify();
    }

    pub(super) fn render_mcp_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let settings = cx.global::<Settings>();
        let mcp_server = settings.mcp_server();
        let mcp_port = settings.mcp_server_port();
        let listening_url = self.active_mcp_listening_url(cx);

        let fallback_states;
        let client_states: &[McpClientState] = if self.mcp_client_states.is_empty() {
            let ep = self.current_mcp_endpoint(cx);
            fallback_states = McpClient::ALL
                .iter()
                .map(|&client| McpClientState {
                    client,
                    binary_path: None,
                    config_display: client.display_config_path().to_string(),
                    status: client.inspect(&ep),
                })
                .collect::<Vec<_>>();
            &fallback_states
        } else {
            &self.mcp_client_states
        };

        let installed_count = client_states
            .iter()
            .filter(|s| s.status.is_installed())
            .count();
        let detected_count = client_states
            .iter()
            .filter(|s| s.binary_path.is_some())
            .count();
        let outdated_count = client_states
            .iter()
            .filter(|s| s.status == McpClientInstallStatus::Outdated)
            .count();

        let status_dot = if listening_url.is_some() {
            p.success
        } else if mcp_server {
            p.warning
        } else {
            p.fg_dim
        };
        let status_headline = match &listening_url {
            Some(url) => format!("Listening on {url}"),
            None if mcp_server => format!("Enabled (port {mcp_port}) — waiting for editor window"),
            None => "Server stopped — enable below to accept MCP requests".to_string(),
        };
        let status_sub = format!(
            "{installed_count} client{} configured · {detected_count} CLI{} detected on PATH",
            if installed_count == 1 { "" } else { "s" },
            if detected_count == 1 { "" } else { "s" },
        );

        let scan_label = if self.mcp_scanning {
            "Scanning…"
        } else {
            "Re-scan"
        };

        let mut summary_actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.));
        if outdated_count > 0 {
            summary_actions = summary_actions.child(action_button(
                p,
                "mcp-sync-all",
                format!("Sync Outdated ({outdated_count})"),
                ButtonStyle::Primary,
                |this, cx| this.sync_outdated_mcp_clients(cx),
                cx,
            ));
        }
        summary_actions = summary_actions
            .child(action_button(
                p,
                "mcp-rescan",
                scan_label,
                ButtonStyle::Secondary,
                |this, cx| {
                    this.trigger_mcp_client_scan(cx);
                    this.status_note = Some(StatusNote::Info(
                        "Scanning AI CLI tools and global MCP configs…".into(),
                    ));
                    cx.notify();
                },
                cx,
            ))
            .child(action_button(
                p,
                "mcp-open-info",
                "Open *mcp-server*",
                ButtonStyle::Secondary,
                |_, cx| open_mcp_info_in_workspace(cx),
                cx,
            ));

        let summary_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(div().size(px(7.)).rounded_full().bg(status_dot))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .child(status_headline),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.fg_dim)
                            .child(status_sub),
                    ),
            )
            .child(summary_actions)
            .into_any_element();

        let server_toggle_row = setting_row(
            p,
            "Local MCP Server",
            "Expose Macros tools over localhost (Streamable HTTP + Bearer token) for external AI clients",
            self.is_overridden("mcp-server", cx),
            self.is_modified("mcp-server", cx).then(|| {
                super::controls::reset_button(
                    p,
                    "reset-mcp-server",
                    |this, cx| {
                        super::reset_option_all_windows("mcp-server", cx);
                        this.refresh_mcp_client_statuses(cx);
                        cx.notify();
                    },
                    cx,
                )
            }),
            toggle_switch(
                p,
                "toggle-mcp-server",
                mcp_server,
                |this, next, cx| {
                    apply_option_all_windows("mcp-server", OptionValue::Bool(next), cx);
                    this.refresh_mcp_client_statuses(cx);
                    cx.notify();
                },
                cx,
            ),
        );

        let port_reset_btn = self.is_modified("mcp-server-port", cx).then(|| {
            super::controls::reset_button(
                p,
                "reset-mcp-server-port",
                |this, cx| {
                    super::reset_option_all_windows("mcp-server-port", cx);
                    this.refresh_mcp_client_statuses(cx);
                    cx.notify();
                },
                cx,
            )
        });

        let port_row = setting_row(
            p,
            "Server Port",
            "Localhost port used by the built-in MCP server (127.0.0.1)",
            self.is_overridden("mcp-server-port", cx),
            port_reset_btn,
            number_stepper(
                p,
                "mcp-port",
                mcp_port.to_string(),
                mcp_port > 1024,
                mcp_port < 65535,
                move |this, cx| {
                    apply_option_all_windows(
                        "mcp-server-port",
                        OptionValue::Int((mcp_port as i64 - 1).max(1024)),
                        cx,
                    );
                    this.refresh_mcp_client_statuses(cx);
                    cx.notify();
                },
                move |this, cx| {
                    apply_option_all_windows(
                        "mcp-server-port",
                        OptionValue::Int((mcp_port as i64 + 1).min(65535)),
                        cx,
                    );
                    this.refresh_mcp_client_statuses(cx);
                    cx.notify();
                },
                cx,
            ),
        );

        let client_rows: Vec<AnyElement> = client_states
            .iter()
            .map(|state| self.render_mcp_client_row(p, state, cx))
            .collect();

        div()
            .flex()
            .flex_col()
            .child(section_card(
                p,
                "LOCAL MCP SERVER",
                vec![summary_row, server_toggle_row, port_row],
            ))
            .child(section_card(p, "AI CLI TOOLS", client_rows))
            .child(
                div()
                    .px(px(2.))
                    .text_size(px(10.5))
                    .text_color(p.fg_dim)
                    .child(
                        "Toggling a client writes or removes only the \"macros\" entry in its global config file, preserving all other settings and MCP servers. Restart an already-running CLI session to pick up changes.",
                    ),
            )
            .into_any_element()
    }

    fn render_mcp_client_row(
        &self,
        p: &Palette,
        state: &McpClientState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let client = state.client;
        let installed = state.status.is_installed();
        let detected = state.binary_path.is_some();

        let mut title_row = div().flex().flex_row().items_center().gap(px(6.)).child(
            div()
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(p.fg)
                .child(client.display_name()),
        );

        // PATH availability pill.
        let (path_label, path_color) = if detected {
            ("Detected", p.success)
        } else {
            ("Not on PATH", p.fg_dim)
        };
        title_row = title_row.child(mcp_pill(p, path_label, path_color, detected));

        // Status pill when outdated or malformed.
        match &state.status {
            McpClientInstallStatus::Outdated => {
                title_row = title_row.child(mcp_pill(p, "Outdated", p.warning, true));
            }
            McpClientInstallStatus::ConfigError(_) => {
                title_row = title_row.child(mcp_pill(p, "Invalid config", p.danger, true));
            }
            McpClientInstallStatus::Installed | McpClientInstallStatus::NotInstalled => {}
        }

        let subtitle: SharedString = match &state.status {
            McpClientInstallStatus::ConfigError(err) => format!(
                "{} — {}",
                state.config_display,
                crate::util::single_line(err)
            )
            .into(),
            McpClientInstallStatus::Outdated => format!(
                "{} — port or token differs from current Macros MCP config",
                state.config_display
            )
            .into(),
            _ => state.config_display.clone().into(),
        };

        let left = div()
            .flex_1()
            .min_w_0()
            .pr(px(12.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(title_row)
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(match &state.status {
                        McpClientInstallStatus::ConfigError(_) => p.danger,
                        _ => p.fg_dim,
                    })
                    .child(subtitle),
            );

        let mut right = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.));

        if state.status == McpClientInstallStatus::Outdated {
            right = right.child(action_button(
                p,
                format!("mcp-sync-{}", client.id()),
                "Sync",
                ButtonStyle::Secondary,
                move |this, cx| this.toggle_mcp_client(client, true, cx),
                cx,
            ));
        }

        right = right.child(toggle_switch(
            p,
            format!("mcp-client-toggle-{}", client.id()),
            installed,
            move |this, next, cx| {
                this.toggle_mcp_client(client, next, cx);
            },
            cx,
        ));

        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(left)
            .child(right)
            .into_any_element()
    }
}

fn mcp_pill(p: &Palette, label: &'static str, color: gpui::Hsla, tinted: bool) -> impl IntoElement {
    let (bg, border, fg) = if tinted {
        (color.opacity(0.16), color.opacity(0.45), color)
    } else {
        (p.control_bg, p.border, color)
    };
    div()
        .px(px(5.))
        .py(px(0.5))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(9.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .child(label)
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::gui_settings::GuiSettingsState;
    use crate::settings_window::{SettingsTab, open_settings_window_tab};
    use crate::theme::Theme;

    #[gpui::test]
    fn mcp_tab_renders_and_updates_server_settings(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let win = cx.add_window(|window, cx| {
            let mut view = SettingsWindow::new(window, cx);
            view.active_tab = SettingsTab::Mcp;
            view.mcp_client_states = vec![
                McpClientState {
                    client: McpClient::ClaudeCode,
                    binary_path: Some("/usr/local/bin/claude".into()),
                    config_display: "~/.claude.json".into(),
                    status: McpClientInstallStatus::Installed,
                },
                McpClientState {
                    client: McpClient::Antigravity,
                    binary_path: Some("/usr/local/bin/agy".into()),
                    config_display: "~/.gemini/config/mcp_config.json".into(),
                    status: McpClientInstallStatus::Outdated,
                },
                McpClientState {
                    client: McpClient::Cursor,
                    binary_path: None,
                    config_display: "~/.cursor/mcp.json".into(),
                    status: McpClientInstallStatus::NotInstalled,
                },
                McpClientState {
                    client: McpClient::Codex,
                    binary_path: None,
                    config_display: "~/.codex/config.toml".into(),
                    status: McpClientInstallStatus::ConfigError("Invalid TOML".into()),
                },
            ];
            view
        });

        win.update(cx, |view, _window, cx| {
            assert_eq!(view.active_tab, SettingsTab::Mcp);
            assert_eq!(
                view.current_mcp_endpoint(cx).url,
                "http://127.0.0.1:7811/mcp"
            );

            apply_option_all_windows("mcp-server", OptionValue::Bool(true), cx);
            apply_option_all_windows("mcp-server-port", OptionValue::Int(7899), cx);
            assert!(cx.global::<Settings>().mcp_server());
            assert_eq!(cx.global::<Settings>().mcp_server_port(), 7899);
            assert_eq!(
                view.current_mcp_endpoint(cx).url,
                "http://127.0.0.1:7899/mcp"
            );
        })
        .unwrap();

        cx.update(|cx| open_settings_window_tab(SettingsTab::Mcp, cx));

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }
}
