//! Multiplexer UI snapshot, effective settings config, auto-startup, and `*multiplexer*` dashboard refresh.

use super::*;

impl Editor {
    /// Publish fresh snapshot, refresh `*multiplexer*` if open, and notify GPUI.
    pub(crate) fn multiplexer_ui_changed(&mut self, cx: &mut Context<Self>) {
        let eff_cfg = self.effective_multiplexer_config(cx);
        self.publish_multiplexer_ui_snapshot_with_config(Some(eff_cfg));
        self.buffer_switcher_refresh_saved_hosts();
        self.refresh_multiplexer_dashboard(cx);
        cx.notify();
    }

    /// Resolve effective multiplexer config by merging `config.json` with any explicit
    /// `init.scm` (`Settings`) and CLI (`--multiplexer-name`, `--multiplexer-ephemeral`) overrides.
    pub(crate) fn effective_multiplexer_config(&self, cx: &gpui::App) -> SavedMultiplexerConfig {
        let mut cfg = load_config(&multiplexer_state_dir());
        let settings = cx.global::<crate::settings::Settings>();
        let defaults = crate::settings::Settings::default();
        let has_override = |key: &str| {
            cx.try_global::<crate::gui_settings::GuiSettingsState>()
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
        cx: &gpui::App,
    ) -> crate::script::MultiplexerUiSnapshot {
        self.build_multiplexer_ui_snapshot(Some(self.effective_multiplexer_config(cx)))
    }

    /// Run optional `multiplexer-auto-start` and `multiplexer-auto-reconnect` on
    /// real GUI launch (never called during tests or `--attach` launches).
    pub(crate) fn multiplexer_auto_startup(&mut self, cx: &mut Context<Self>) {
        let state_dir = multiplexer_state_dir();
        self.multiplexer_auto_startup_with_dir(&state_dir, cx);
    }

    pub(crate) fn multiplexer_auto_startup_with_dir(
        &mut self,
        state_dir: &Path,
        cx: &mut Context<Self>,
    ) {
        let cfg = self.effective_multiplexer_config(cx);
        if cfg.auto_start && self.multiplexer_host.is_none() {
            self.run_editor_command(
                crate::script::EditorCommand::Multiplexer(
                    crate::script::MultiplexerCmd::HostStart {
                        transport: String::new(),
                    },
                ),
                cx,
            );
        }
        if cfg.auto_reconnect {
            let saved = load_hosts(state_dir);
            for h in saved {
                if !self.multiplexer_clients.connections.contains_key(&h.alias) {
                    self.multiplexer_connect(
                        h.alias,
                        h.url,
                        h.token,
                        h.cert_fingerprint,
                        false,
                        cx,
                    );
                }
            }
        }
    }

    /// Publish fresh host + client multiplexer state to the Scheme read snapshot.
    pub(crate) fn publish_multiplexer_ui_snapshot(&self) {
        self.publish_multiplexer_ui_snapshot_with_config(None);
    }

    fn publish_multiplexer_ui_snapshot_with_config(&self, eff_cfg: Option<SavedMultiplexerConfig>) {
        let snap = self.build_multiplexer_ui_snapshot(eff_cfg);
        self.script.set_multiplexer_ui_snapshot(snap);
    }

    pub(crate) fn build_multiplexer_ui_snapshot(
        &self,
        eff_cfg: Option<SavedMultiplexerConfig>,
    ) -> crate::script::MultiplexerUiSnapshot {
        let mut snap = crate::script::MultiplexerUiSnapshot::default();
        let state_dir = multiplexer_state_dir();
        let cfg = eff_cfg.unwrap_or_else(|| load_config(&state_dir));
        snap.config = crate::script::MultiplexerConfigSnap {
            transport: match cfg.transport {
                TransportMode::Tailnet => "tailscale".into(),
                TransportMode::LocalHttps => "local-https".into(),
            },
            device_name: cfg.hostname,
            auth_policy: match cfg.auth_policy {
                AuthPolicyKind::OwnerOnly => "owner-only".into(),
                AuthPolicyKind::TailnetAllowlist => "tailnet-allowlist".into(),
                AuthPolicyKind::Token => "token".into(),
            },
            allowlist: cfg.allowlist,
            local_port: cfg.local_https_port,
            control_url: cfg.control_url,
            ephemeral: cfg.ephemeral,
            auto_start: cfg.auto_start,
            auto_reconnect: cfg.auto_reconnect,
        };
        let paired_records = if let Some(host) = &self.multiplexer_host {
            host.server.paired_tokens().list()
        } else {
            crate::multiplexer::tokens::load_paired_tokens(&state_dir)
        };
        snap.paired_devices = paired_records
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
        snap.saved_hosts = load_hosts(&state_dir)
            .into_iter()
            .map(|h| crate::script::MultiplexerSavedHostSnap {
                alias: h.alias,
                url: h.url,
                fingerprint: h.cert_fingerprint.unwrap_or_default(),
                has_token: h.token.as_deref().is_some_and(|t| !t.is_empty()),
            })
            .collect();

        if let Some(host) = &self.multiplexer_host {
            let host_name = host.sync.lock().unwrap().host_name.clone();
            let transport_label = match host.transport_mode {
                TransportMode::Tailnet => "tailscale",
                TransportMode::LocalHttps => "local-https",
            };
            let status = host.status();
            let (state, url, auth_url, tailnet_ip, bind_addr_opt, fqdn, fingerprint) = match status
            {
                crate::multiplexer::transport::TransportStatus::Disconnected => (
                    "connecting",
                    Some("connecting to Tailscale control plane…".to_string()),
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                crate::multiplexer::transport::TransportStatus::ProvisioningCert { fqdn } => (
                    "provisioning",
                    Some(format!("provisioning HTTPS cert for {fqdn}")),
                    None,
                    None,
                    None,
                    Some(fqdn),
                    None,
                ),
                crate::multiplexer::transport::TransportStatus::NeedsAuth { auth_url } => {
                    ("needs-auth", None, Some(auth_url), None, None, None, None)
                }
                crate::multiplexer::transport::TransportStatus::NeedsHttpsEnabled {
                    admin_dns_url,
                    message,
                } => (
                    "needs-https",
                    Some(message),
                    Some(admin_dns_url),
                    None,
                    None,
                    None,
                    None,
                ),
                crate::multiplexer::transport::TransportStatus::Online {
                    fqdn,
                    base_url,
                    bind_addr,
                    cert_fingerprint,
                    ..
                } => {
                    let (ts_ip, local_bind) = match host.transport_mode {
                        TransportMode::Tailnet => (Some(bind_addr), None),
                        TransportMode::LocalHttps => (None, Some(bind_addr)),
                    };
                    (
                        "listening",
                        Some(base_url),
                        None,
                        ts_ip,
                        local_bind,
                        Some(fqdn),
                        cert_fingerprint,
                    )
                }
                crate::multiplexer::transport::TransportStatus::Error { message } => {
                    ("error", Some(message), None, None, None, None, None)
                }
            };
            snap.host_active = true;
            snap.host_name = host_name;
            snap.host_transport = transport_label.to_string();
            snap.host_state = state.to_string();
            snap.host_url = url.unwrap_or_default();
            snap.host_auth_url = auth_url.unwrap_or_default();
            snap.host_tailnet_ip = tailnet_ip.unwrap_or_default();
            snap.host_bind_addr = bind_addr_opt.unwrap_or_default();
            snap.host_fqdn = fqdn.unwrap_or_default();
            snap.host_fingerprint = fingerprint.unwrap_or_default();
            snap.host_owner_login = match &*host.server.auth_handle().lock().unwrap() {
                crate::multiplexer::transport::AuthPolicy::OwnerOnly {
                    owner_login: Some(login),
                    ..
                } => login.clone(),
                _ => String::new(),
            };
            snap.host_clients = host
                .connected_clients()
                .into_iter()
                .map(|c| crate::script::MultiplexerClientInfoSnap {
                    client_id: c.client_id,
                    user_label: c.peer_label,
                    device_name: c.client_name,
                    access: format!("{:?}", c.permissions.level).to_lowercase(),
                })
                .collect();
            if let Some(p) = host.active_pairing() {
                snap.pairing_code = p.code.clone();
                snap.pairing_uri = p.uri.clone();
                snap.pairing_qr_path = host
                    .active_qr_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                snap.pairing_ttl_secs = p
                    .expires_at
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs();
            }
            let total = self.inactive.len() + 1;
            let allowed = self.multiplexer_list_buffers().len();
            snap.shared_count = allowed;
            snap.excluded_count = total.saturating_sub(allowed);
        }

        snap.focused_host = self
            .multiplexer_clients
            .focused_host
            .clone()
            .unwrap_or_default();
        let mut seen_remote_names = HashSet::new();
        for conn in self.multiplexer_clients.connections.values() {
            snap.connected_hosts
                .push(crate::script::MultiplexerConnectedHostSnap {
                    alias: conn.alias.clone(),
                    url: conn.url.clone(),
                    connected: conn.connected,
                    host_name: conn
                        .session
                        .as_ref()
                        .map(|s| s.host.clone())
                        .unwrap_or_else(|| conn.alias.clone()),
                    cwd: self
                        .multiplexer_clients
                        .remote_term_for_buffer(&self.active.name)
                        .filter(|rt| rt.host_alias == conn.alias)
                        .and_then(|rt| rt.snapshot.cwd.clone())
                        .or_else(|| conn.session.as_ref().map(|s| s.cwd.clone()))
                        .unwrap_or_default(),
                    buffer_count: conn.remote_buffers.len(),
                    last_error: conn.last_error.clone().unwrap_or_default(),
                });
            for b in &conn.remote_buffers {
                let full_name = remote_buffer_name(&conn.alias, &b.name);
                seen_remote_names.insert(full_name.clone());
                snap.remote_buffers
                    .push(crate::script::MultiplexerRemoteBufferSnap {
                        alias: conn.alias.clone(),
                        full_name,
                        remote_name: b.name.clone(),
                        kind: b.kind.as_str().to_string(),
                        modified: b.modified,
                        read_only: b.read_only,
                        buf_id: b.buf_id,
                    });
            }
        }
        // Preserve remote classification for open remote buffers even after disconnect!
        for doc in self.docs() {
            if let Some(r) = doc.remote.as_deref()
                && seen_remote_names.insert(doc.name.clone())
            {
                snap.remote_buffers
                    .push(crate::script::MultiplexerRemoteBufferSnap {
                        alias: r.host_alias.clone(),
                        full_name: doc.name.clone(),
                        remote_name: r.remote_name.clone(),
                        kind: r.kind.as_str().to_string(),
                        modified: doc.modified,
                        read_only: doc.read_only,
                        buf_id: r.remote_buf_id,
                    });
            }
        }
        snap.connected_hosts.sort_by(|a, b| a.alias.cmp(&b.alias));
        snap.remote_buffers.sort_by(|a, b| {
            a.alias
                .cmp(&b.alias)
                .then(a.remote_name.cmp(&b.remote_name))
        });

        snap
    }

    /// Ask `*multiplexer*` in Scheme to redraw itself if it's currently open.
    pub(crate) fn refresh_multiplexer_dashboard(&mut self, cx: &mut Context<Self>) {
        if self.active.name == "*multiplexer*"
            || self.inactive.iter().any(|d| d.name == "*multiplexer*")
        {
            self.run_script("(multiplexer-refresh-if-open)", cx);
        }
    }
}

/// Attach a language major mode and tree-sitter [`Highlighter`] to a remote
/// buffer based on its remote path or filename (without setting `doc.path`, so
/// local file watchers and disk saves never touch the local filesystem).
pub(super) fn attach_remote_language(doc: &mut Document, path_or_name: &str) {
    let p = Path::new(path_or_name);
    let Some(lang) = language_for_path(p) else {
        return;
    };
    if lang == "scheme" {
        doc.modes = scheme_mode_stack(false);
        doc.highlighter = Highlighter::scheme();
    } else {
        doc.modes = ModeStack::with_major(Mode::new(lang).with_language(lang));
        doc.highlighter = Highlighter::for_language(lang);
    }
    if let Some(h) = doc.highlighter.as_mut() {
        h.reparse(doc.buffer.rope());
    }
}
