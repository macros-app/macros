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

fn format_pairing_ttl(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    if mins == 0 {
        format!("{rem}s")
    } else if rem == 0 {
        format!("{mins}m")
    } else {
        format!("{mins}m {rem}s")
    }
}

fn host_status_container(
    status_details: impl IntoElement,
    host_btn_row: impl IntoElement,
) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(9.))
        .child(status_details)
        .child(host_btn_row)
}

impl SettingsWindow {
    /// Copy the active `macros+pair://` pairing URL (including the full SHA-256
    /// cert fingerprint in Local HTTPS mode), minting a fresh 5-minute single-use
    /// pairing code on demand if none is currently active.
    pub(super) fn copy_or_create_pairing_url(&mut self, cx: &mut Context<Self>) {
        let snap = self.current_multiplexer_snapshot(cx);
        if !snap.pairing_uri.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(snap.pairing_uri.clone()));
            let msg = if snap.pairing_code.is_empty() {
                "Copied pairing URL to clipboard".to_string()
            } else {
                format!("Copied pairing URL ({}) to clipboard", snap.pairing_code)
            };
            self.status_note = Some(StatusNote::Info(msg.into()));
            cx.notify();
            return;
        }

        dispatch_multiplexer_command(
            EditorCommand::Multiplexer(crate::script::MultiplexerCmd::HostCreatePairing),
            cx,
        );
        let updated = self.current_multiplexer_snapshot(cx);
        if !updated.pairing_uri.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(updated.pairing_uri.clone()));
            let msg = if updated.pairing_code.is_empty() {
                "Copied pairing URL to clipboard (expires in 5m)".to_string()
            } else {
                format!(
                    "Copied pairing URL ({}) to clipboard (expires in 5m)",
                    updated.pairing_code
                )
            };
            self.status_note = Some(StatusNote::Info(msg.into()));
        } else {
            self.status_note = Some(StatusNote::Info(
                "Start hosting before generating a pairing URL".into(),
            ));
        }
        cx.notify();
    }

    /// Revoke the currently active pairing code.
    pub(super) fn revoke_pairing_code(&mut self, cx: &mut Context<Self>) {
        dispatch_multiplexer_command(
            EditorCommand::Multiplexer(crate::script::MultiplexerCmd::HostRevokePairing),
            cx,
        );
        self.status_note = Some(StatusNote::Info("Pairing code revoked".into()));
        cx.notify();
    }

    fn build_host_status_sections(
        &self,
        p: &Palette,
        snap: &crate::script::MultiplexerUiSnapshot,
        transport_for_start: String,
        cx: &mut Context<Self>,
    ) -> (gpui::Div, gpui::Div) {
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

        let primary_host_btn = if is_active {
            action_button(
                p,
                "multiplexer-stop-host",
                "Stop Hosting",
                ButtonStyle::Danger,
                |this, cx| {
                    dispatch_multiplexer_command(
                        EditorCommand::Multiplexer(crate::script::MultiplexerCmd::HostStop),
                        cx,
                    );
                    this.status_note = Some(StatusNote::Info("Server stopped".into()));
                    cx.notify();
                },
                cx,
            )
        } else {
            let tr = transport_for_start;
            action_button(
                p,
                "multiplexer-start-host",
                "Start Hosting",
                ButtonStyle::Primary,
                move |this, cx| {
                    dispatch_multiplexer_command(
                        EditorCommand::Multiplexer(crate::script::MultiplexerCmd::HostStart {
                            transport: tr.clone(),
                        }),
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

        let mut status_details = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.))
                    .child(div().size(px(8.)).flex_none().rounded_full().bg(dot_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child(status_label),
                    ),
            );

        if is_active && snap.host_state == "listening" {
            let endpoint = snap.host_url.clone();
            let copy_endpoint = endpoint.clone();
            let clients_n = snap.host_clients.len();
            let shared_n = snap.shared_count;
            let excl_n = snap.excluded_count;
            status_details = status_details
                .child(
                    div()
                        .id("multiplexer-copy-endpoint")
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5))
                        .text_color(p.accent)
                        .cursor(gpui::CursorStyle::PointingHand)
                        .hover(|s| s.underline())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !copy_endpoint.is_empty() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy_endpoint.clone(),
                                ));
                                this.status_note = Some(StatusNote::Info(
                                    "Copied host endpoint URL to clipboard".into(),
                                ));
                                cx.notify();
                            }
                        }))
                        .child(endpoint),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(10.5))
                        .text_color(p.fg_dim)
                        .child(format!(
                            "{clients_n} connected client(s) · {shared_n} shared, {excl_n} private buffer(s)"
                        )),
                );
            if !snap.pairing_uri.is_empty() {
                let pairing_line = match (snap.pairing_code.is_empty(), snap.pairing_ttl_secs) {
                    (false, secs) if secs > 0 => format!(
                        "Pairing code {} · single-use (expires in {})",
                        snap.pairing_code,
                        format_pairing_ttl(secs)
                    ),
                    (false, _) => format!("Pairing code {} · single-use", snap.pairing_code),
                    (true, secs) if secs > 0 => format!(
                        "Pairing URL active · single-use (expires in {})",
                        format_pairing_ttl(secs)
                    ),
                    (true, _) => "Pairing URL active · single-use".to_string(),
                };
                status_details = status_details.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(10.5))
                        .text_color(p.success)
                        .child(pairing_line),
                );
            }
        } else if is_active && !snap.host_auth_url.is_empty() {
            status_details = status_details.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(10.5))
                    .text_color(p.accent)
                    .child(snap.host_auth_url.clone()),
            );
        } else if !is_active {
            status_details = status_details.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(10.5))
                    .text_color(p.fg_dim)
                    .child(
                        "Share buffers, terminals, and grids securely with other Macros instances.",
                    ),
            );
        }

        let mut host_btn_row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.));

        if is_active && snap.host_state == "listening" && !snap.host_url.is_empty() {
            host_btn_row = host_btn_row.child(action_button(
                p,
                "multiplexer-copy-pairing-url",
                "Copy Pairing URL",
                ButtonStyle::Secondary,
                |this, cx| this.copy_or_create_pairing_url(cx),
                cx,
            ));
            if !snap.pairing_uri.is_empty() {
                host_btn_row = host_btn_row.child(action_button(
                    p,
                    "multiplexer-revoke-pairing",
                    "Revoke Code",
                    ButtonStyle::Secondary,
                    |this, cx| this.revoke_pairing_code(cx),
                    cx,
                ));
            }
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

        (status_details, host_btn_row)
    }

    pub(super) fn render_multiplexer_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let snap = self.current_multiplexer_snapshot(cx);
        let cfg = self.current_multiplexer_config(cx);

        // --- Card 1: Host Status & Start/Stop Controls -----------------------
        let transport_for_start = match cfg.transport {
            TransportMode::Tailnet => "tailscale".to_string(),
            TransportMode::LocalHttps => "local-https".to_string(),
        };

        let (status_details, host_btn_row) =
            self.build_host_status_sections(p, &snap, transport_for_start, cx);

        let host_status_row =
            host_status_container(status_details, host_btn_row).into_any_element();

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
                            EditorCommand::Multiplexer(
                                crate::script::MultiplexerCmd::SetConfigField {
                                    key: "transport".into(),
                                    value: val,
                                },
                            ),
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
                            EditorCommand::Multiplexer(
                                crate::script::MultiplexerCmd::SetConfigField {
                                    key: "auth-policy".into(),
                                    value: val,
                                },
                            ),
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
                            EditorCommand::Multiplexer(
                                crate::script::MultiplexerCmd::SetConfigField {
                                    key: "ephemeral".into(),
                                    value: if next { "true" } else { "false" }.into(),
                                },
                            ),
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
                        EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                            key: "resize-policy".into(),
                            value: val,
                        }),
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
                        EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                            key: "auto-start".into(),
                            value: if next { "true" } else { "false" }.into(),
                        }),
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
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(dev.device_name.clone()),
                                )
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(10.5))
                                        .text_color(p.fg_dim)
                                        .child(detail),
                                ),
                        )
                        .child(action_button(
                            p,
                            SharedString::from(format!("multiplexer-revoke-token-{idx}")),
                            "Revoke",
                            ButtonStyle::Danger,
                            move |this, cx| {
                                dispatch_multiplexer_command(
                                    EditorCommand::Multiplexer(
                                        crate::script::MultiplexerCmd::HostRevokeToken(
                                            dev_id.clone(),
                                        ),
                                    ),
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
                        EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                            key: "auto-reconnect".into(),
                            value: if next { "true" } else { "false" }.into(),
                        }),
                        cx,
                    );
                },
                cx,
            ),
        ));

        // Connected hosts first
        let mut shown_hosts = 0usize;
        for (idx, conn) in snap.connected_hosts.iter().enumerate() {
            shown_hosts += 1;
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
                .child(div().size(px(7.)).flex_none().rounded_full().bg(dot))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(p.fg)
                        .child(alias.clone()),
                );
            if is_focused {
                title_row = title_row.child(
                    div()
                        .flex_none()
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
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(10.5))
                                .text_color(p.fg_dim)
                                .child(detail),
                        ),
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
                                        EditorCommand::Multiplexer(
                                            crate::script::MultiplexerCmd::FocusHost(
                                                if is_focused {
                                                    String::new()
                                                } else {
                                                    focus_alias.clone()
                                                },
                                            ),
                                        ),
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
                                    EditorCommand::Multiplexer(
                                        crate::script::MultiplexerCmd::Disconnect(
                                            disc_alias.clone(),
                                        ),
                                    ),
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
                                    EditorCommand::Multiplexer(
                                        crate::script::MultiplexerCmd::Disconnect(
                                            forget_alias.clone(),
                                        ),
                                    ),
                                    cx,
                                );
                                dispatch_multiplexer_command(
                                    EditorCommand::Multiplexer(
                                        crate::script::MultiplexerCmd::RemoveSavedHost(
                                            forget_alias.clone(),
                                        ),
                                    ),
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
            shown_hosts += 1;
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
                                .child(
                                    div()
                                        .size(px(7.))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(p.fg_dim.opacity(0.5)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(alias.clone()),
                                ),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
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
                                    EditorCommand::Multiplexer(
                                        crate::script::MultiplexerCmd::Connect {
                                            alias: alias.clone(),
                                            url: url.clone(),
                                            token: token.clone(),
                                            fingerprint: fp.clone(),
                                            save: true,
                                        },
                                    ),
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
                                    EditorCommand::Multiplexer(
                                        crate::script::MultiplexerCmd::RemoveSavedHost(
                                            forget_alias.clone(),
                                        ),
                                    ),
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

        if shown_hosts == 0 {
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Bounds, Entity, Pixels, TestAppContext, Window, size};

    use super::*;
    use crate::gui_settings::GuiSettingsState;
    use crate::script::MultiplexerUiSnapshot;
    use crate::settings::Settings;
    use crate::theme::Theme;

    struct HostStatusProbe {
        settings_win: Entity<SettingsWindow>,
        snap: MultiplexerUiSnapshot,
        card_width: f32,
        status_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
        buttons_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    }

    impl gpui::Render for HostStatusProbe {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::from_theme(cx.global::<Theme>(), false);
            let snap = self.snap.clone();
            let (status_details, host_btn_row) = self.settings_win.update(cx, |win, cx| {
                win.build_host_status_sections(&p, &snap, "tailscale".into(), cx)
            });

            let status_slot = self.status_bounds.clone();
            let buttons_slot = self.buttons_bounds.clone();

            let status_probe = div()
                .w_full()
                .min_w_0()
                .relative()
                .child(status_details)
                .child(
                    gpui::canvas(
                        move |bounds, _, _| {
                            *status_slot.borrow_mut() = Some(bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                );

            let buttons_probe = div().w_full().relative().child(host_btn_row).child(
                gpui::canvas(
                    move |bounds, _, _| {
                        *buttons_slot.borrow_mut() = Some(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

            div()
                .w(px(self.card_width))
                .child(host_status_container(status_probe, buttons_probe))
        }
    }

    #[gpui::test]
    fn host_status_text_and_buttons_never_overlap_in_tailscale_needs_auth_or_listening(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let settings_win = cx.add_window(SettingsWindow::new).entity(cx).unwrap();

        let cases = [
            (
                "needs-auth-default-width",
                550.0,
                MultiplexerUiSnapshot {
                    host_active: true,
                    host_state: "needs-auth".into(),
                    host_transport: "tailscale".into(),
                    host_auth_url: "https://login.tailscale.com/a/g5c5460528aefc3f9".into(),
                    ..Default::default()
                },
            ),
            (
                "needs-auth-narrow-width",
                360.0,
                MultiplexerUiSnapshot {
                    host_active: true,
                    host_state: "needs-auth".into(),
                    host_transport: "tailscale".into(),
                    host_auth_url: "https://login.tailscale.com/a/g5c5460528aefc3f9".into(),
                    ..Default::default()
                },
            ),
            (
                "listening-long-url",
                550.0,
                MultiplexerUiSnapshot {
                    host_active: true,
                    host_state: "listening".into(),
                    host_transport: "tailscale".into(),
                    host_url: "https://macros-kyles-macbook-pro.tail123456.ts.net".into(),
                    ..Default::default()
                },
            ),
            (
                "listening-active-pairing-default-width",
                550.0,
                MultiplexerUiSnapshot {
                    host_active: true,
                    host_state: "listening".into(),
                    host_transport: "local-https".into(),
                    host_url: "https://127.0.0.1:7820".into(),
                    pairing_code: "K7M4-Q9PX".into(),
                    pairing_uri: format!(
                        "macros+pair://127.0.0.1:7820?fp={}&code=K7M4-Q9PX",
                        "a".repeat(64)
                    ),
                    pairing_ttl_secs: 285,
                    ..Default::default()
                },
            ),
            (
                "listening-active-pairing-narrow-width",
                360.0,
                MultiplexerUiSnapshot {
                    host_active: true,
                    host_state: "listening".into(),
                    host_transport: "local-https".into(),
                    host_url: "https://127.0.0.1:7820".into(),
                    pairing_code: "K7M4-Q9PX".into(),
                    pairing_uri: format!(
                        "macros+pair://127.0.0.1:7820?fp={}&code=K7M4-Q9PX",
                        "a".repeat(64)
                    ),
                    pairing_ttl_secs: 285,
                    ..Default::default()
                },
            ),
            ("stopped", 550.0, MultiplexerUiSnapshot::default()),
        ];

        for (name, card_width, snap) in cases {
            let status_bounds = Rc::new(RefCell::new(None));
            let buttons_bounds = Rc::new(RefCell::new(None));
            let sb = status_bounds.clone();
            let bb = buttons_bounds.clone();
            let sw = settings_win.clone();

            let (_probe, vcx) = cx.add_window_view(move |_window, _cx| HostStatusProbe {
                settings_win: sw,
                snap,
                card_width,
                status_bounds: sb,
                buttons_bounds: bb,
            });
            let handle = vcx.window_handle();
            vcx.simulate_window_resize(handle, size(px(820.0), px(620.0)));
            vcx.update(|window, _| window.refresh());
            vcx.run_until_parked();

            let s = status_bounds
                .borrow()
                .unwrap_or_else(|| panic!("{name}: status bounds not measured"));
            let b = buttons_bounds
                .borrow()
                .unwrap_or_else(|| panic!("{name}: button bounds not measured"));

            assert!(
                s.size.height > px(0.) && s.size.width > px(0.),
                "{name}: expected non-empty status bounds, got {s:?}"
            );
            assert!(
                b.size.height > px(0.) && b.size.width > px(0.),
                "{name}: expected non-empty button bounds, got {b:?}"
            );
            assert!(
                b.top() >= s.bottom(),
                "{name}: action buttons ({b:?}) overlapped status text ({s:?})"
            );
            assert!(
                s.right() <= px(card_width + 0.5) && b.right() <= px(card_width + 0.5),
                "{name}: content exceeded card width {card_width}: status={s:?}, buttons={b:?}"
            );
            if name == "needs-auth-narrow-width" || name == "listening-active-pairing-narrow-width"
            {
                assert!(
                    b.size.height > px(30.),
                    "{name}: expected action buttons to wrap onto multiple lines at {card_width}px, got {b:?}"
                );
            }
        }
    }

    #[test]
    fn format_pairing_ttl_formats_minutes_and_seconds() {
        assert_eq!(format_pairing_ttl(0), "0s");
        assert_eq!(format_pairing_ttl(45), "45s");
        assert_eq!(format_pairing_ttl(60), "1m");
        assert_eq!(format_pairing_ttl(300), "5m");
        assert_eq!(format_pairing_ttl(285), "4m 45s");
    }

    #[gpui::test]
    fn copy_pairing_url_generates_full_fingerprint_uri_reuses_active_and_revokes(
        cx: &mut TestAppContext,
    ) {
        use std::net::{IpAddr, Ipv4Addr};
        use std::sync::Arc;

        use crate::editor::Editor;
        use crate::multiplexer::AccessLevel;
        use crate::multiplexer::config::parse_pair_uri;
        use crate::multiplexer::transport::local_https::LocalHttpsTransport;
        use crate::multiplexer::transport::{AuthPolicy, MultiplexerTransport};
        use crate::workspace::Workspace;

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

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let expected_fp = transport
            .cert_fingerprint()
            .expect("LocalHttpsTransport should expose a SHA-256 cert fingerprint");
        assert_eq!(expected_fp.len(), 64);

        let editor = ws.read_with(cx, |w, _| w.editor().clone()).unwrap();
        editor.update(cx, |ed, cx| {
            ed.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "test-token".into(),
                    level: AccessLevel::Owner,
                },
                "test-host".into(),
                cx,
            );
        });

        let settings_win = cx.add_window(SettingsWindow::new).entity(cx).unwrap();

        // Initially no pairing code is active.
        let initial_snap = settings_win.update(cx, |win, cx| win.current_multiplexer_snapshot(cx));
        assert!(initial_snap.host_active);
        assert_eq!(initial_snap.host_state, "listening");
        assert!(initial_snap.pairing_uri.is_empty());
        assert!(initial_snap.pairing_code.is_empty());

        // First click generates a complete macros+pair:// URI with the full SHA-256 fingerprint
        // and copies it to the clipboard.
        settings_win.update(cx, |win, cx| win.copy_or_create_pairing_url(cx));
        let first_clip = cx
            .update(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .expect("clipboard should contain the generated pairing URL");
        let parsed_first = parse_pair_uri(&first_clip)
            .unwrap_or_else(|e| panic!("invalid pairing URI {first_clip:?}: {e}"));
        assert_eq!(parsed_first.authority, transport.authority());
        assert_eq!(
            parsed_first.fingerprint.as_deref(),
            Some(expected_fp.as_str()),
            "pairing URL must include the full 64-char SHA-256 cert fingerprint"
        );
        assert!(!parsed_first.code.is_empty());

        // Calling copy_or_create_pairing_url again while the code is still active re-copies
        // the same pairing URL instead of rotating the code.
        settings_win.update(cx, |win, cx| win.copy_or_create_pairing_url(cx));
        let second_clip = cx
            .update(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .expect("clipboard should contain the active pairing URL");
        assert_eq!(second_clip, first_clip);

        // Revoking clears the active pairing code.
        settings_win.update(cx, |win, cx| win.revoke_pairing_code(cx));
        let revoked_snap = settings_win.update(cx, |win, cx| win.current_multiplexer_snapshot(cx));
        assert!(revoked_snap.pairing_uri.is_empty());
        assert!(revoked_snap.pairing_code.is_empty());

        // Next click mints a fresh pairing code with the same full cert fingerprint.
        settings_win.update(cx, |win, cx| win.copy_or_create_pairing_url(cx));
        let third_clip = cx
            .update(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .expect("clipboard should contain the newly generated pairing URL");
        let parsed_third = parse_pair_uri(&third_clip).unwrap();
        assert_eq!(
            parsed_third.fingerprint.as_deref(),
            Some(expected_fp.as_str())
        );
        assert_ne!(parsed_third.code, parsed_first.code);

        // Clean up host + temporary QR PNG.
        editor.update(cx, |ed, cx| ed.stop_multiplexer_host("test cleanup", cx));
    }
}
