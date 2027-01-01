//! Buffer Multiplexer primitives for `scheme/multiplexer.scm`, `scheme/helm.scm`,
//! and `scheme/ui-ibuffer.scm`. Reads come from the editor-published
//! [`MultiplexerUiSnapshot`] (plus persisted `multiplexer/config.json` and `multiplexer/hosts.json`);
//! mutations queue [`EditorCommand`]s.

use macros_scheme::SchemeValue;

use crate::multiplexer::config::{AuthPolicyKind, TransportMode, load_config, load_hosts};
use crate::multiplexer::multiplexer_state_dir;

use super::*;

fn s(v: &str) -> SchemeValue {
    SchemeValue::String(v.to_string())
}

fn b(v: bool) -> SchemeValue {
    SchemeValue::Bool(v)
}

fn i(v: usize) -> SchemeValue {
    SchemeValue::Int(v as i64)
}

fn pair(k: &str, v: SchemeValue) -> SchemeValue {
    SchemeValue::List(vec![s(k), v])
}

fn opt_str(v: &SchemeValue) -> Option<String> {
    match v {
        SchemeValue::Bool(false) | SchemeValue::Void => None,
        _ => steel_string(v).filter(|s| !s.is_empty()),
    }
}

/// Like [`opt_str`], but preserves empty string `""` as `Some("")` so pressing
/// RET on a remote prompt with an empty default submits `Some("")` instead of cancel.
fn prompt_opt_str(v: &SchemeValue) -> Option<String> {
    match v {
        SchemeValue::Bool(false) | SchemeValue::Void => None,
        _ => steel_string(v),
    }
}

/// Register the buffer-multiplexer primitives under [`Section::Multiplexer`].
pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, multiplexer, .. } = ctx;
    reg.section(Section::Multiplexer);

    {
        // (multiplexer-host-status) → alist of the active host's state, transport, URL,
        // Tailscale browser-login URL, connected clients, active pairing QR, and
        // shared/excluded buffer counts.
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-host-status", move || -> SchemeValue {
            let st = lock_recover(&shared);
            let clients: Vec<SchemeValue> = st
                .host_clients
                .iter()
                .map(|c| {
                    SchemeValue::List(vec![
                        i(c.client_id as usize),
                        s(&c.user_label),
                        s(&c.device_name),
                        s(&c.access),
                    ])
                })
                .collect();
            let paired_devices: Vec<SchemeValue> = st
                .paired_devices
                .iter()
                .map(|d| {
                    SchemeValue::List(vec![
                        s(&d.id),
                        s(&d.device_name),
                        s(&d.access),
                        i(d.created_at as usize),
                        i(d.last_seen.unwrap_or(0) as usize),
                    ])
                })
                .collect();
            SchemeValue::List(vec![
                pair("active", b(st.host_active)),
                pair("host-name", s(&st.host_name)),
                pair("transport", s(&st.host_transport)),
                pair("state", s(&st.host_state)),
                pair("url", s(&st.host_url)),
                pair("auth-url", s(&st.host_auth_url)),
                pair("tailnet-ip", s(&st.host_tailnet_ip)),
                pair("bind-addr", s(&st.host_bind_addr)),
                pair("fqdn", s(&st.host_fqdn)),
                pair("fingerprint", s(&st.host_fingerprint)),
                pair("owner-login", s(&st.host_owner_login)),
                pair("clients", SchemeValue::List(clients)),
                pair("paired-devices", SchemeValue::List(paired_devices)),
                pair("pairing-code", s(&st.pairing_code)),
                pair("pairing-uri", s(&st.pairing_uri)),
                pair("pairing-qr-path", s(&st.pairing_qr_path)),
                pair("pairing-ttl", i(st.pairing_ttl_secs as usize)),
                pair("shared-count", i(st.shared_count)),
                pair("excluded-count", i(st.excluded_count)),
            ])
        });
    }

    {
        // (multiplexer-connected-hosts) → list of `(alias url connected? host-name buffer-count last-error)`
        // for every remote host this session is connected or reconnecting to.
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-connected-hosts", move || -> SchemeValue {
            let st = lock_recover(&shared);
            let rows: Vec<SchemeValue> = st
                .connected_hosts
                .iter()
                .map(|h| {
                    SchemeValue::List(vec![
                        s(&h.alias),
                        s(&h.url),
                        b(h.connected),
                        s(&h.host_name),
                        i(h.buffer_count),
                        s(&h.last_error),
                    ])
                })
                .collect();
            SchemeValue::List(rows)
        });
    }

    {
        // (multiplexer-remote-buffers) → list of `(alias full-name remote-name kind modified? read-only? buf-id)`
        // for every buffer advertised by connected remote hosts (`full-name` is `host:name`).
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-remote-buffers", move || -> SchemeValue {
            let st = lock_recover(&shared);
            let rows: Vec<SchemeValue> = st
                .remote_buffers
                .iter()
                .map(|r| {
                    SchemeValue::List(vec![
                        s(&r.alias),
                        s(&r.full_name),
                        s(&r.remote_name),
                        s(&r.kind),
                        b(r.modified),
                        b(r.read_only),
                        i(r.buf_id as usize),
                    ])
                })
                .collect();
            SchemeValue::List(rows)
        });
    }

    {
        // (multiplexer-saved-hosts) → list of `(alias url pinned-fingerprint has-token?)`
        // read from the editor-published snapshot (no disk I/O on the engine thread).
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-saved-hosts", move || -> SchemeValue {
            let st = lock_recover(&shared);
            let rows: Vec<SchemeValue> = if !st.config.transport.is_empty() {
                st.saved_hosts
                    .iter()
                    .map(|h| {
                        SchemeValue::List(vec![
                            s(&h.alias),
                            s(&h.url),
                            s(&h.fingerprint),
                            b(h.has_token),
                        ])
                    })
                    .collect()
            } else {
                drop(st);
                load_hosts(&multiplexer_state_dir())
                    .into_iter()
                    .map(|h| {
                        SchemeValue::List(vec![
                            s(&h.alias),
                            s(&h.url),
                            s(h.cert_fingerprint.as_deref().unwrap_or("")),
                            b(h.token.as_deref().is_some_and(|t| !t.is_empty())),
                        ])
                    })
                    .collect()
            };
            SchemeValue::List(rows)
        });
    }

    {
        // (multiplexer-config) → alist of the effective multiplexer configuration (`transport`,
        // `device-name`, `auth-policy`, `allowlist`, `local-port`, `control-url`, `ephemeral`).
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-config", move || -> SchemeValue {
            let st = lock_recover(&shared);
            let build_alist = |transport: &str,
                               device_name: &str,
                               auth_policy: &str,
                               allowlist: &[String],
                               local_port: usize,
                               control_url: &str,
                               ephemeral: bool,
                               auto_start: bool,
                               auto_reconnect: bool| {
                SchemeValue::List(vec![
                    pair("transport", s(transport)),
                    pair("device-name", s(device_name)),
                    pair("auth-policy", s(auth_policy)),
                    pair("allowlist", s(&allowlist.join(","))),
                    pair("local-port", i(local_port)),
                    pair("control-url", s(control_url)),
                    pair("ephemeral", b(ephemeral)),
                    pair("auto-start", b(auto_start)),
                    pair("auto-reconnect", b(auto_reconnect)),
                ])
            };
            if !st.config.transport.is_empty() {
                let c = &st.config;
                return build_alist(
                    &c.transport,
                    &c.device_name,
                    &c.auth_policy,
                    &c.allowlist,
                    c.local_port as usize,
                    &c.control_url,
                    c.ephemeral,
                    c.auto_start,
                    c.auto_reconnect,
                );
            }
            drop(st);
            let cfg = load_config(&multiplexer_state_dir());
            let transport_str = match cfg.transport {
                TransportMode::Tailnet => "tailscale",
                TransportMode::LocalHttps => "local-https",
            };
            let policy_str = match cfg.auth_policy {
                AuthPolicyKind::OwnerOnly => "owner-only",
                AuthPolicyKind::TailnetAllowlist => "tailnet-allowlist",
                AuthPolicyKind::Token => "token",
            };
            build_alist(
                transport_str,
                &cfg.hostname,
                policy_str,
                &cfg.allowlist,
                cfg.local_https_port as usize,
                &cfg.control_url,
                cfg.ephemeral,
                cfg.auto_start,
                cfg.auto_reconnect,
            )
        });
    }

    {
        // (multiplexer-remote-buffer-host name) → the remote host alias if `name` is an
        // advertised `host:name` remote buffer, else `""`.
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-remote-buffer-host", move |name: String| -> String {
            let st = lock_recover(&shared);
            if let Some(found) = st.remote_buffers.iter().find(|r| r.full_name == name) {
                return found.alias.clone();
            }
            if let Some((alias, _)) = name.split_once(':')
                && st.connected_hosts.iter().any(|h| h.alias == alias)
            {
                return alias.to_string();
            }
            String::new()
        });
    }

    // (multiplexer-host-start transport): start hosting this session over `"local-https"`
    // or `"tailscale"` (registers a dedicated Tailscale device via browser login).
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-start",
        (transport: String) => EditorCommand::Multiplexer(MultiplexerCmd::HostStart { transport })
    );

    // (multiplexer-host-stop): stop hosting this session and close all remote client connections.
    register_cmd!(reg, queue, "multiplexer-host-stop", () => EditorCommand::Multiplexer(MultiplexerCmd::HostStop));

    // (multiplexer-host-create-pairing): generate a 5-minute single-use pairing code and
    // render a crisp inline PNG QR code for `*multiplexer*`.
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-create-pairing",
        () => EditorCommand::Multiplexer(MultiplexerCmd::HostCreatePairing)
    );

    // (multiplexer-host-revoke-pairing): immediately revoke any active pairing code and
    // remove its temporary QR PNG file.
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-revoke-pairing",
        () => EditorCommand::Multiplexer(MultiplexerCmd::HostRevokePairing)
    );

    // (multiplexer-host-revoke-token id): revoke a persisted paired device token by id
    // and disconnect any active WebSocket sessions using it.
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-revoke-token",
        (id: String) => EditorCommand::Multiplexer(MultiplexerCmd::HostRevokeToken(id))
    );

    // (multiplexer-host-kick-client id): disconnect a connected remote client by id.
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-kick-client",
        (NonNeg64(id): NonNeg64) => EditorCommand::Multiplexer(MultiplexerCmd::HostKickClient(id))
    );

    // (multiplexer-host-set-auth-policy policy): set and persist the host auth policy
    // (`"owner-only"`, `"tailnet-allowlist"`, or `"token"`).
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-set-auth-policy",
        (policy: String) => EditorCommand::Multiplexer(MultiplexerCmd::HostSetAuthPolicy(policy))
    );

    // (multiplexer-host-set-allowlist csv): set and persist the comma-separated Tailnet
    // user allowlist (`"alice@ex.com,bob@ex.com:ro"`).
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-set-allowlist",
        (csv: String) => EditorCommand::Multiplexer(MultiplexerCmd::HostSetAllowlist(csv))
    );

    // (multiplexer-host-set-buffer-shared name shared?): explicitly share or hide buffer `name`.
    register_cmd!(
        reg,
        queue,
        "multiplexer-host-set-buffer-shared",
        (name: String, shared: bool) => EditorCommand::Multiplexer(MultiplexerCmd::HostSetBufferShared { name, shared })
    );

    // (multiplexer-connect alias url token fingerprint): connect to a remote Macros multiplexer
    // host under short alias `alias` (pass `#f` or `""` for optional token/fingerprint).
    register_cmd!(
        reg,
        queue,
        "multiplexer-connect",
        (alias: String, url: String, token: SchemeValue, fingerprint: SchemeValue) => {
            EditorCommand::Multiplexer(MultiplexerCmd::Connect {
                alias,
                url,
                token: opt_str(&token),
                fingerprint: opt_str(&fingerprint),
                save: true,
            })
        }
    );

    // (multiplexer-pair pair-uri alias): exchange a `macros+pair://...` URI for a
    // persistent host token, save it to `hosts.json`, and connect (`alias` may be `#f`/`""`).
    register_cmd!(
        reg,
        queue,
        "multiplexer-pair",
        (pair_uri: String, alias: SchemeValue) => EditorCommand::Multiplexer(MultiplexerCmd::Pair {
            pair_uri,
            alias: opt_str(&alias),
        })
    );

    // (multiplexer-disconnect alias): disconnect from remote host `alias`.
    register_cmd!(
        reg,
        queue,
        "multiplexer-disconnect",
        (alias: String) => EditorCommand::Multiplexer(MultiplexerCmd::Disconnect(alias))
    );

    // (multiplexer-remove-saved-host alias): forget a saved host entry from `hosts.json`.
    register_cmd!(
        reg,
        queue,
        "multiplexer-remove-saved-host",
        (alias: String) => EditorCommand::Multiplexer(MultiplexerCmd::RemoveSavedHost(alias))
    );

    // (multiplexer-focused-host) → active remote-focused host alias, or `""` in hybrid mode.
    {
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-focused-host", move || -> String {
            lock_recover(&shared).focused_host.clone()
        });
    }

    // (multiplexer-host-cwd alias) → remote host's reported working directory, or `""`.
    {
        let shared = multiplexer.clone();
        reg.register_fn("multiplexer-host-cwd", move |alias: String| -> String {
            let st = lock_recover(&shared);
            st.connected_hosts
                .iter()
                .find(|h| h.alias == alias)
                .map(|h| h.cwd.clone())
                .unwrap_or_default()
        });
    }

    // (multiplexer-attach-launch?) → `#t` while launching a `macros --attach` session
    // (used by `session.scm` to skip local desktop restore/save).
    reg.register_fn("multiplexer-attach-launch?", || -> bool {
        crate::launch::is_multiplexer_attach_launch()
    });

    // (multiplexer-focus-host alias): enter remote-focused mode for `alias`, or pass `""`
    // to return to hybrid mode.
    register_cmd!(
        reg,
        queue,
        "multiplexer-focus-host",
        (alias: String) => EditorCommand::Multiplexer(MultiplexerCmd::FocusHost(alias))
    );

    // (multiplexer-open-remote-file alias path): ask remote host `alias` to open `path`
    // and switch to the remote buffer once it opens.
    register_cmd!(
        reg,
        queue,
        "multiplexer-open-remote-file",
        (alias: String, path: String) => EditorCommand::Multiplexer(MultiplexerCmd::OpenRemoteFile { alias, path })
    );

    // (multiplexer-spawn-terminal alias directory): ask remote host `alias` to spawn
    // a new terminal buffer (empty alias targets the focused/active remote host;
    // empty directory uses the host/terminal cwd) and switch to it once advertised.
    register_cmd!(
        reg,
        queue,
        "multiplexer-spawn-terminal",
        (alias: String, directory: String) => EditorCommand::Multiplexer(MultiplexerCmd::SpawnTerminal {
            alias,
            directory,
        })
    );

    // (multiplexer-open-magit alias directory): ask remote host `alias` to open
    // Magit status for the git repository enclosing `directory` (empty directory
    // uses the active remote terminal's live OSC 7 cwd or remote file's parent dir)
    // and switch to `alias:*magit*` once advertised.
    register_cmd!(
        reg,
        queue,
        "multiplexer-open-magit",
        (alias: String, directory: String) => EditorCommand::Multiplexer(MultiplexerCmd::OpenMagit {
            alias,
            directory,
        })
    );

    // (multiplexer-open-remote-buffer alias remote-name): open or switch to remote buffer
    // `alias:remote-name` on connected host `alias`.
    register_cmd!(
        reg,
        queue,
        "multiplexer-open-remote-buffer",
        (alias: String, remote_name: String) => EditorCommand::Multiplexer(MultiplexerCmd::OpenRemoteBuffer {
            alias,
            remote_name,
        })
    );

    // (multiplexer-prompt-answer value): reply to a host-initiated remote prompt (`#f` cancels; `""` submits empty).
    register_cmd!(
        reg,
        queue,
        "multiplexer-prompt-answer",
        (val: SchemeValue) => EditorCommand::Multiplexer(MultiplexerCmd::PromptAnswer(prompt_opt_str(&val)))
    );

    // (multiplexer-set-config key value): update one field in `<state_dir>/multiplexer/config.json`.
    register_cmd!(
        reg,
        queue,
        "multiplexer-set-config",
        (key: String, value: String) => EditorCommand::Multiplexer(MultiplexerCmd::SetConfigField { key, value })
    );
}
