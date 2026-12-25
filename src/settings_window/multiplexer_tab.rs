//! Multiplexer tab inside the Settings OS window:
//! - Live host status + Start / Stop hosting + Open `*multiplexer*` dashboard
//! - Persistent host configuration (`multiplexer/config.json`) with `init.scm` badges
//! - Saved & connected remote hosts (Connect / Disconnect / Focus / Forget + Attach/Pair)

use gpui::{
    AnyElement, ColorExt, Context, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::*, px,
};

use crate::multiplexer::TerminalResizePolicy;
use crate::multiplexer::config::{AuthPolicyKind, TransportMode};
use crate::script::EditorCommand;

use super::controls::{
    ButtonStyle, DropdownItem, Palette, action_button, dropdown, section_card, setting_row,
    text_input, toggle_switch,
};
use super::{
    DropdownId, FieldId, SettingsWindow, StatusNote, dispatch_multiplexer_command,
    open_multiplexer_dashboard_in_workspace,
};

impl SettingsWindow {
    pub(super) fn render_multiplexer_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let snap = self.current_multiplexer_snapshot(cx);
        let cfg = self.current_multiplexer_config(cx);

        // --- Card 1: Host Status & Start/Stop Controls -----------------------
        let (dot_color, status_label) = if !snap.host_active {
            (p.fg_dim, "Stopped".to_string())
        } else {
            match snap.host_state.as_str() {
                "listening" => (p.success, format!("Listening ({})", snap.host_transport)),
                "connecting" => (p.warning, "Connecting to Tailscale…".to_string()),
                "needs-auth" => (
                    p.warning,
                    "Waiting for Tailscale browser approval…".to_string(),
                ),
                "needs-https" => (
                    p.warning,
                    "Enable HTTPS Certificates in Tailscale Admin".to_string(),
                ),
                "provisioning" | "starting" => {
                    (p.warning, "Provisioning HTTPS certificate…".to_string())
                }
                "error" => (p.danger, format!("Error: {}", snap.host_url)),
                other => (p.fg_muted, other.to_string()),
            }
        };

        let is_active = snap.host_active;
        let transport_for_start = match cfg.transport {
            TransportMode::Tailnet => "tailscale".to_string(),
            TransportMode::LocalHttps => "local-https".to_string(),
        };

        let primary_host_btn = if is_active {
            action_button(
                p,
                "multiplexer-stop-host",
                "Stop Hosting",
                ButtonStyle::Danger,
                |this, cx| {
                    dispatch_multiplexer_command(EditorCommand::MultiplexerHostStop, cx);
                    this.status_note = Some(StatusNote::Info("Server stopped".into()));
                    cx.notify();
                },
                cx,
            )
        } else {
            let tr = transport_for_start.clone();
            action_button(
                p,
                "multiplexer-start-host",
                "Start Hosting",
                ButtonStyle::Primary,
                move |this, cx| {
                    dispatch_multiplexer_command(
                        EditorCommand::MultiplexerHostStart {
                            transport: tr.clone(),
                        },
                        cx,
                    );
                    this.status_note = Some(StatusNote::StartingServer);
                    cx.notify();
                },
                cx,
            )
        };

        let open_dashboard_btn = action_button(
            p,
            "multiplexer-open-dashboard",
            "Open *multiplexer* Dashboard",
            ButtonStyle::Secondary,
            |_, cx| open_multiplexer_dashboard_in_workspace(cx),
            cx,
        );

        let mut status_details = div().flex().flex_col().gap(px(2.)).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.))
                .child(div().size(px(8.)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(p.fg)
                        .child(status_label),
                ),
        );

        if is_active && snap.host_state == "listening" {
            let endpoint = snap.host_url.clone();
            let clients_n = snap.host_clients.len();
            let shared_n = snap.shared_count;
            let excl_n = snap.excluded_count;
            status_details = status_details
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.accent)
                        .child(endpoint.clone()),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(p.fg_dim)
                        .child(format!(
                            "{clients_n} connected client(s) · {shared_n} shared, {excl_n} private buffer(s)"
                        )),
                );
        } else if is_active && !snap.host_auth_url.is_empty() {
            status_details = status_details.child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.accent)
                    .child(snap.host_auth_url.clone()),
            );
        } else if !is_active {
            status_details =
                status_details.child(div().text_size(px(10.5)).text_color(p.fg_dim).child(
                    "Share buffers, terminals, and grids securely with other Macros instances.",
                ));
        }

        let mut host_btn_row = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.));

        if is_active && snap.host_state == "listening" && !snap.host_url.is_empty() {
            let copy_url = snap.host_url.clone();
            host_btn_row = host_btn_row.child(action_button(
                p,
                "multiplexer-copy-url",
                "Copy URL",
                ButtonStyle::Secondary,
                move |this, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_url.clone()));
                    this.status_note = Some(StatusNote::Info(
                        "Copied host endpoint URL to clipboard".into(),
                    ));
                    cx.notify();
                },
                cx,
            ));
        } else if is_active && !snap.host_auth_url.is_empty() {
            let auth_url = snap.host_auth_url.clone();
            host_btn_row = host_btn_row.child(action_button(
                p,
                "multiplexer-open-auth-url",
                "Open Browser URL",
                ButtonStyle::Primary,
                move |this, cx| {
                    cx.open_url(&auth_url);
                    this.status_note =
                        Some(StatusNote::Info("Opened Tailscale URL in browser".into()));
                    cx.notify();
                },
                cx,
            ));
        }
        host_btn_row = host_btn_row
            .child(primary_host_btn)
            .child(open_dashboard_btn);

        let host_status_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(div().flex_1().min_w_0().child(status_details))
            .child(host_btn_row)
            .into_any_element();

        // --- Card 2: Host Configuration --------------------------------------
        let is_tailscale = cfg.transport == TransportMode::Tailnet;
        let transport_label = if is_tailscale {
            "Tailscale"
        } else {
            "Local HTTPS"
        };

        let mut config_rows: Vec<AnyElement> = vec![
            setting_row(
                p,
                "Transport",
                "Network transport used when hosting this session",
                self.is_overridden("multiplexer-transport", cx),
                None,
                dropdown(
                    self,
                    p,
                    DropdownId::MultiplexerTransport,
                    transport_label.to_string(),
                    vec![
                        DropdownItem {
                            value: "tailscale".into(),
                            label: "Tailscale".into(),
                        },
                        DropdownItem {
                            value: "local-https".into(),
                            label: "Local HTTPS".into(),
                        },
                    ],
                    false,
                    220.,
                    |_, val, cx| {
                        dispatch_multiplexer_command(
                            EditorCommand::MultiplexerSetConfigField {
                                key: "transport".into(),
                                value: val,
                            },
                            cx,
                        );
                    },
                    cx,
                ),
            ),
            setting_row(
                p,
                "Device Name",
                "Hostname advertised on Tailscale or in remote buffer prefixes",
                self.is_overridden("multiplexer-hostname", cx),
                None,
                text_input(
                    self,
                    p,
                    FieldId::MultiplexerHostname,
                    "macros-host",
                    Some(220.),
                    cx,
                ),
            ),
        ];

        if !is_tailscale {
            config_rows.push(setting_row(
                p,
                "Local HTTPS Port",
                "TCP port bound on localhost for Local HTTPS mode",
                self.is_overridden("multiplexer-local-https-port", cx),
                None,
                text_input(
                    self,
                    p,
                    FieldId::MultiplexerLocalPort,
                    "7820",
                    Some(110.),
                    cx,
                ),
            ));
        } else {
            let auth_label = match cfg.auth_policy {
                AuthPolicyKind::OwnerOnly => "Owner Only",
                AuthPolicyKind::TailnetAllowlist => "Tailnet Allowlist",
                AuthPolicyKind::Token => "Bearer Token",
            };
            config_rows.push(setting_row(
                p,
                "Auth Policy",
                "Who on your tailnet may connect to this host",
                self.is_overridden("multiplexer-auth-policy", cx),
                None,
                dropdown(
                    self,
                    p,
                    DropdownId::MultiplexerAuthPolicy,
                    auth_label.to_string(),
                    vec![
                        DropdownItem {
                            value: "owner-only".into(),
                            label: "Owner Only".into(),
                        },
                        DropdownItem {
                            value: "tailnet-allowlist".into(),
                            label: "Tailnet Allowlist".into(),
                        },
                        DropdownItem {
                            value: "token".into(),
                            label: "Bearer Token".into(),
                        },
                    ],
                    false,
                    180.,
                    |_, val, cx| {
                        dispatch_multiplexer_command(
                            EditorCommand::MultiplexerSetConfigField {
                                key: "auth-policy".into(),
                                value: val,
                            },
                            cx,
                        );
                    },
                    cx,
                ),
            ));

            if cfg.auth_policy == AuthPolicyKind::TailnetAllowlist {
                config_rows.push(setting_row(
                    p,
                    "Allowed Logins",
                    "Comma-separated Tailscale logins (append :ro for read-only)",
                    false,
                    None,
                    text_input(
                        self,
                        p,
                        FieldId::MultiplexerAllowlist,
                        "alice@example.com, bob@example.com:ro",
                        Some(260.),
                        cx,
                    ),
                ));
            }

            config_rows.push(setting_row(
                p,
                "Ephemeral Node",
                "Register as an ephemeral Tailscale device that auto-removes when stopped",
                self.is_overridden("multiplexer-ephemeral", cx),
                None,
                toggle_switch(
                    p,
                    "toggle-multiplexer-ephemeral",
                    cfg.ephemeral,
                    |_, next, cx| {
                        dispatch_multiplexer_command(
                            EditorCommand::MultiplexerSetConfigField {
                                key: "ephemeral".into(),
                                value: if next { "true" } else { "false" }.into(),
                            },
                            cx,
                        );
                    },
                    cx,
                ),
            ));

            config_rows.push(setting_row(
                p,
                "Control Plane URL",
                "Tailscale or Headscale coordination server URL",
                self.is_overridden("multiplexer-control-url", cx),
                None,
                text_input(
                    self,
                    p,
                    FieldId::MultiplexerControlUrl,
                    "https://controlplane.tailscale.com",
                    Some(260.),
                    cx,
                ),
            ));
        }

        let resize_label = match cfg.resize_policy {
            TerminalResizePolicy::Active => "Active Client",
            TerminalResizePolicy::Smallest => "Smallest Client",
            TerminalResizePolicy::Host => "Host Window",
        };
        config_rows.push(setting_row(
            p,
            "Terminal Resize Policy",
            "Which client controls PTY dimensions for shared terminals",
            self.is_overridden("multiplexer-terminal-resize-policy", cx),
            None,
            dropdown(
                self,
                p,
                DropdownId::MultiplexerResizePolicy,
                resize_label.to_string(),
                vec![
                    DropdownItem {
                        value: "active".into(),
                        label: "Active Client".into(),
                    },
                    DropdownItem {
                        value: "smallest".into(),
                        label: "Smallest Client".into(),
                    },
                    DropdownItem {
                        value: "host".into(),
                        label: "Host Window".into(),
                    },
                ],
                false,
                168.,
                |_, val, cx| {
                    dispatch_multiplexer_command(
                        EditorCommand::MultiplexerSetConfigField {
                            key: "resize-policy".into(),
                            value: val,
                        },
                        cx,
                    );
                },
                cx,
            ),
        ));

        config_rows.push(setting_row(
            p,
            "Auto-Start Hosting on Launch",
            "Automatically start the buffer multiplexer host when Macros opens",
            self.is_overridden("multiplexer-auto-start", cx),
            None,
            toggle_switch(
                p,
                "toggle-multiplexer-auto-start",
                cfg.auto_start,
                |_, next, cx| {
                    dispatch_multiplexer_command(
                        EditorCommand::MultiplexerSetConfigField {
                            key: "auto-start".into(),
                            value: if next { "true" } else { "false" }.into(),
                        },
                        cx,
                    );
                },
                cx,
            ),
        ));

        config_rows.push(setting_row(
            p,
            "Excluded Buffers",
            "Comma-separated glob patterns kept private unless explicitly shared",
            self.is_overridden("multiplexer-exclude-patterns", cx),
            None,
            text_input(
                self,
                p,
                FieldId::MultiplexerExcludePatterns,
                "*authinfo*, .env*, *.pem",
                Some(260.),
                cx,
            ),
        ));

        // --- Card 2b: Persistent Paired Devices ------------------------------
        let mut paired_rows: Vec<AnyElement> = Vec::new();
        if snap.paired_devices.is_empty() {
            paired_rows.push(
                div()
                    .text_size(px(11.))
                    .text_color(p.fg_dim)
                    .child("No paired devices yet. Pair a client with a QR code to persist device access across restarts.")
                    .into_any_element(),
            );
        } else {
            for (idx, dev) in snap.paired_devices.iter().enumerate() {
                let dev_id = dev.id.clone();
                let short_id: String = dev.id.chars().take(8).collect();
                let detail = format!("{} · id {short_id}", dev.access);
                paired_rows.push(
                    div()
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
                                        .text_size(px(12.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(dev.device_name.clone()),
                                )
                                .child(
                                    div().text_size(px(10.5)).text_color(p.fg_dim).child(detail),
                                ),
                        )
                        .child(action_button(
                            p,
                            SharedString::from(format!("multiplexer-revoke-token-{idx}")),
                            "Revoke",
                            ButtonStyle::Danger,
                            move |this, cx| {
                                dispatch_multiplexer_command(
                                    EditorCommand::MultiplexerHostRevokeToken(dev_id.clone()),
                                    cx,
                                );
                                this.status_note =
                                    Some(StatusNote::Info("Paired device revoked".into()));
                                cx.notify();
                            },
                            cx,
                        ))
                        .into_any_element(),
                );
            }
        }

        // --- Card 3: Saved & Connected Remote Hosts --------------------------
        let saved_full =
            crate::multiplexer::config::load_hosts(&crate::multiplexer::multiplexer_state_dir());
        let mut host_rows: Vec<AnyElement> = Vec::new();
        host_rows.push(setting_row(
            p,
            "Auto-Reconnect Saved Hosts",
            "Automatically reconnect to saved remote hosts when Macros launches",
            self.is_overridden("multiplexer-auto-reconnect", cx),
            None,
            toggle_switch(
                p,
                "toggle-multiplexer-auto-reconnect",
                cfg.auto_reconnect,
                |_, next, cx| {
                    dispatch_multiplexer_command(
                        EditorCommand::MultiplexerSetConfigField {
                            key: "auto-reconnect".into(),
                            value: if next { "true" } else { "false" }.into(),
                        },
                        cx,
                    );
                },
                cx,
            ),
        ));

        // Connected hosts first
        for (idx, conn) in snap.connected_hosts.iter().enumerate() {
            let alias = conn.alias.clone();
            let is_focused = snap.focused_host == alias;
            let dot = if conn.connected { p.success } else { p.warning };
            let detail = if conn.connected {
                format!("{} · {} buffer(s)", conn.url, conn.buffer_count)
            } else if conn.last_error.is_empty() {
                format!("{} · connecting…", conn.url)
            } else {
                format!("{} · {}", conn.url, conn.last_error)
            };

            let focus_alias = alias.clone();
            let disc_alias = alias.clone();
            let forget_alias = alias.clone();

            let mut title_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(div().size(px(7.)).rounded_full().bg(dot))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(p.fg)
                        .child(alias.clone()),
                );
            if is_focused {
                title_row = title_row.child(
                    div()
                        .px(px(5.))
                        .py(px(0.5))
                        .rounded_full()
                        .bg(p.accent.opacity(0.2))
                        .text_size(px(9.5))
                        .text_color(p.accent)
                        .child("Focused"),
                );
            }

            let row = div()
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
                        .child(title_row)
                        .child(div().text_size(px(10.5)).text_color(p.fg_dim).child(detail)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .when(conn.connected, |d| {
                            d.child(action_button(
                                p,
                                format!("multiplexer-focus-{idx}"),
                                if is_focused { "Unfocus" } else { "Focus" },
                                ButtonStyle::Secondary,
                                move |this, cx| {
                                    dispatch_multiplexer_command(
                                        EditorCommand::MultiplexerFocusHost(if is_focused {
                                            String::new()
                                        } else {
                                            focus_alias.clone()
                                        }),
                                        cx,
                                    );
                                    this.status_note = None;
                                    cx.notify();
                                },
                                cx,
                            ))
                        })
                        .child(action_button(
                            p,
                            format!("multiplexer-disc-{idx}"),
                            "Disconnect",
                            ButtonStyle::Secondary,
                            move |this, cx| {
                                dispatch_multiplexer_command(
                                    EditorCommand::MultiplexerDisconnect(disc_alias.clone()),
                                    cx,
                                );
                                this.status_note = None;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(action_button(
                            p,
                            format!("multiplexer-forget-conn-{idx}"),
                            "Forget",
                            ButtonStyle::Danger,
                            move |this, cx| {
                                dispatch_multiplexer_command(
                                    EditorCommand::MultiplexerDisconnect(forget_alias.clone()),
                                    cx,
                                );
                                dispatch_multiplexer_command(
                                    EditorCommand::MultiplexerRemoveSavedHost(forget_alias.clone()),
                                    cx,
                                );
                                this.status_note = None;
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .into_any_element();
            host_rows.push(row);
        }

        // Saved hosts not currently connected
        for (idx, host) in saved_full.into_iter().enumerate() {
            if snap.connected_hosts.iter().any(|c| c.alias == host.alias) {
                continue;
            }
            let alias = host.alias.clone();
            let url = host.url.clone();
            let token = host.token.clone();
            let fp = host.cert_fingerprint.clone();
            let forget_alias = alias.clone();

            let row = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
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
                                .child(div().size(px(7.)).rounded_full().bg(p.fg_dim.opacity(0.5)))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(alias.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(p.fg_dim)
                                .child(SharedString::from(url.clone())),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(action_button(
                            p,
                            format!("multiplexer-connect-{idx}"),
                            "Connect",
                            ButtonStyle::Primary,
                            move |this, cx| {
                                dispatch_multiplexer_command(
                                    EditorCommand::MultiplexerConnect {
                                        alias: alias.clone(),
                                        url: url.clone(),
                                        token: token.clone(),
                                        fingerprint: fp.clone(),
                                        save: true,
                                    },
                                    cx,
                                );
                                this.status_note = Some(StatusNote::ConnectingHost(alias.clone()));
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(action_button(
                            p,
                            format!("multiplexer-forget-saved-{idx}"),
                            "Forget",
                            ButtonStyle::Danger,
                            move |this, cx| {
                                dispatch_multiplexer_command(
                                    EditorCommand::MultiplexerRemoveSavedHost(forget_alias.clone()),
                                    cx,
                                );
                                this.status_note = None;
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .into_any_element();
            host_rows.push(row);
        }

        if host_rows.is_empty() {
            host_rows.push(
                div()
                    .text_size(px(11.))
                    .text_color(p.fg_dim)
                    .child("No saved remote hosts yet. Paste a pairing URI or host URL below to connect.")
                    .into_any_element(),
            );
        }

        // Attach / Pair new host input row
        let attach_row = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(p.fg)
                    .child("Attach or Pair Remote Host"),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(text_input(
                        self,
                        p,
                        FieldId::MultiplexerAttachTarget,
                        "macros+pair://... or https://host.ts.net",
                        None,
                        cx,
                    )))
                    .child(text_input(
                        self,
                        p,
                        FieldId::MultiplexerAttachAlias,
                        "Alias (optional)",
                        Some(130.),
                        cx,
                    ))
                    .child(action_button(
                        p,
                        "multiplexer-attach-submit",
                        "Attach",
                        ButtonStyle::Primary,
                        |this, cx| this.submit_multiplexer_attach(cx),
                        cx,
                    )),
            )
            .into_any_element();
        host_rows.push(attach_row);

        div()
            .flex()
            .flex_col()
            .child(section_card(
                p,
                "THIS SESSION (HOST)",
                vec![host_status_row],
            ))
            .child(section_card(p, "HOST CONFIGURATION", config_rows))
            .child(section_card(p, "PAIRED DEVICES", paired_rows))
            .child(section_card(p, "REMOTE HOSTS", host_rows))
            .into_any_element()
    }
}
