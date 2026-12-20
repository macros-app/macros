//! Buffer Multiplexer (`mux`) primitives for `scheme/mux.scm`, `scheme/helm.scm`,
//! and `scheme/ui-ibuffer.scm`. Reads come from the editor-published
//! [`MuxUiSnapshot`] (plus persisted `mux/config.json` and `mux/hosts.json`);
//! mutations queue [`EditorCommand`]s.

use steel::rvals::SteelVal;

use crate::mux::config::{AuthPolicyKind, TransportMode, load_config, load_hosts};
use crate::mux::mux_state_dir;

use super::*;

fn s(v: &str) -> SteelVal {
    SteelVal::StringV(v.to_string().into())
}

fn b(v: bool) -> SteelVal {
    SteelVal::BoolV(v)
}

fn i(v: usize) -> SteelVal {
    SteelVal::IntV(v as isize)
}

fn pair(k: &str, v: SteelVal) -> SteelVal {
    SteelVal::ListV(vec![s(k), v].into())
}

fn opt_str(v: &SteelVal) -> Option<String> {
    match v {
        SteelVal::BoolV(false) | SteelVal::Void => None,
        _ => steel_string(v).filter(|s| !s.is_empty()),
    }
}

/// Like [`opt_str`], but preserves empty string `""` as `Some("")` so pressing
/// RET on a remote prompt with an empty default submits `Some("")` instead of cancel.
fn prompt_opt_str(v: &SteelVal) -> Option<String> {
    match v {
        SteelVal::BoolV(false) | SteelVal::Void => None,
        _ => steel_string(v),
    }
}

/// Register the buffer-multiplexer primitives under [`Section::Mux`].
pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, mux, .. } = ctx;
    reg.section(Section::Mux);

    {
        // (mux-host-status) → alist of the active host's state, transport, URL,
        // Tailscale browser-login URL, connected clients, active pairing QR, and
        // shared/excluded buffer counts.
        let shared = mux.clone();
        reg.register_fn("mux-host-status", move || -> SteelVal {
            let st = shared.lock().unwrap();
            let clients: Vec<SteelVal> = st
                .host_clients
                .iter()
                .map(|c| {
                    SteelVal::ListV(
                        vec![
                            i(c.client_id as usize),
                            s(&c.user_label),
                            s(&c.device_name),
                            s(&c.access),
                        ]
                        .into(),
                    )
                })
                .collect();
            SteelVal::ListV(
                vec![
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
                    pair("clients", SteelVal::ListV(clients.into())),
                    pair("pairing-code", s(&st.pairing_code)),
                    pair("pairing-uri", s(&st.pairing_uri)),
                    pair("pairing-qr-path", s(&st.pairing_qr_path)),
                    pair("pairing-ttl", i(st.pairing_ttl_secs as usize)),
                    pair("shared-count", i(st.shared_count)),
                    pair("excluded-count", i(st.excluded_count)),
                ]
                .into(),
            )
        });
    }

    {
        // (mux-connected-hosts) → list of `(alias url connected? host-name buffer-count last-error)`
        // for every remote host this session is connected or reconnecting to.
        let shared = mux.clone();
        reg.register_fn("mux-connected-hosts", move || -> SteelVal {
            let st = shared.lock().unwrap();
            let rows: Vec<SteelVal> = st
                .connected_hosts
                .iter()
                .map(|h| {
                    SteelVal::ListV(
                        vec![
                            s(&h.alias),
                            s(&h.url),
                            b(h.connected),
                            s(&h.host_name),
                            i(h.buffer_count),
                            s(&h.last_error),
                        ]
                        .into(),
                    )
                })
                .collect();
            SteelVal::ListV(rows.into())
        });
    }

    {
        // (mux-remote-buffers) → list of `(alias full-name remote-name kind modified? read-only? buf-id)`
        // for every buffer advertised by connected remote hosts (`full-name` is `host:name`).
        let shared = mux.clone();
        reg.register_fn("mux-remote-buffers", move || -> SteelVal {
            let st = shared.lock().unwrap();
            let rows: Vec<SteelVal> = st
                .remote_buffers
                .iter()
                .map(|r| {
                    SteelVal::ListV(
                        vec![
                            s(&r.alias),
                            s(&r.full_name),
                            s(&r.remote_name),
                            s(&r.kind),
                            b(r.modified),
                            b(r.read_only),
                            i(r.buf_id as usize),
                        ]
                        .into(),
                    )
                })
                .collect();
            SteelVal::ListV(rows.into())
        });
    }

    {
        // (mux-saved-hosts) → list of `(alias url pinned-fingerprint has-token?)`
        // read from the editor-published snapshot (no disk I/O on the engine thread).
        let shared = mux.clone();
        reg.register_fn("mux-saved-hosts", move || -> SteelVal {
            let st = shared.lock().unwrap();
            let rows: Vec<SteelVal> = if !st.config.transport.is_empty() {
                st.saved_hosts
                    .iter()
                    .map(|h| {
                        SteelVal::ListV(
                            vec![
                                s(&h.alias),
                                s(&h.url),
                                s(&h.fingerprint),
                                b(h.has_token),
                            ]
                            .into(),
                        )
                    })
                    .collect()
            } else {
                drop(st);
                load_hosts(&mux_state_dir())
                    .into_iter()
                    .map(|h| {
                        SteelVal::ListV(
                            vec![
                                s(&h.alias),
                                s(&h.url),
                                s(h.cert_fingerprint.as_deref().unwrap_or("")),
                                b(h.token.as_deref().is_some_and(|t| !t.is_empty())),
                            ]
                            .into(),
                        )
                    })
                    .collect()
            };
            SteelVal::ListV(rows.into())
        });
    }

    {
        // (mux-config) → alist of the effective mux configuration (`transport`,
        // `device-name`, `auth-policy`, `allowlist`, `local-port`, `control-url`, `ephemeral`).
        let shared = mux.clone();
        reg.register_fn("mux-config", move || -> SteelVal {
            let st = shared.lock().unwrap();
            if !st.config.transport.is_empty() {
                let c = &st.config;
                return SteelVal::ListV(
                    vec![
                        pair("transport", s(&c.transport)),
                        pair("device-name", s(&c.device_name)),
                        pair("auth-policy", s(&c.auth_policy)),
                        pair("allowlist", s(&c.allowlist.join(","))),
                        pair("local-port", i(c.local_port as usize)),
                        pair("control-url", s(&c.control_url)),
                        pair("ephemeral", b(c.ephemeral)),
                    ]
                    .into(),
                );
            }
            drop(st);
            let cfg = load_config(&mux_state_dir());
            let transport_str = match cfg.transport {
                TransportMode::Tailnet => "tailscale",
                TransportMode::LocalHttps => "local-https",
            };
            let policy_str = match cfg.auth_policy {
                AuthPolicyKind::OwnerOnly => "owner-only",
                AuthPolicyKind::TailnetAllowlist => "tailnet-allowlist",
                AuthPolicyKind::Token => "token",
            };
            SteelVal::ListV(
                vec![
                    pair("transport", s(transport_str)),
                    pair("device-name", s(&cfg.hostname)),
                    pair("auth-policy", s(policy_str)),
                    pair("allowlist", s(&cfg.allowlist.join(","))),
                    pair("local-port", i(cfg.local_https_port as usize)),
                    pair("control-url", s(&cfg.control_url)),
                    pair("ephemeral", b(cfg.ephemeral)),
                ]
                .into(),
            )
        });
    }

    {
        // (mux-remote-buffer-host name) → the remote host alias if `name` is an
        // advertised `host:name` remote buffer, else `""`.
        let shared = mux.clone();
        reg.register_fn("mux-remote-buffer-host", move |name: String| -> String {
            let st = shared.lock().unwrap();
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

    // (mux-host-start transport): start hosting this session over `"local-https"`
    // or `"tailscale"` (registers a dedicated Tailscale device via browser login).
    register_cmd!(
        reg,
        queue,
        "mux-host-start",
        (transport: String) => EditorCommand::MuxHostStart { transport }
    );

    // (mux-host-stop): stop hosting this session and close all remote client connections.
    register_cmd!(reg, queue, "mux-host-stop", () => EditorCommand::MuxHostStop);

    // (mux-host-create-pairing): generate a 5-minute single-use pairing code and
    // render a crisp inline PNG QR code for `*mux*`.
    register_cmd!(
        reg,
        queue,
        "mux-host-create-pairing",
        () => EditorCommand::MuxHostCreatePairing
    );

    // (mux-host-revoke-pairing): immediately revoke any active pairing code and
    // remove its temporary QR PNG file.
    register_cmd!(
        reg,
        queue,
        "mux-host-revoke-pairing",
        () => EditorCommand::MuxHostRevokePairing
    );

    // (mux-host-kick-client id): disconnect a connected remote client by id.
    register_cmd!(
        reg,
        queue,
        "mux-host-kick-client",
        (id: isize) => EditorCommand::MuxHostKickClient(id.max(0) as u64)
    );

    // (mux-host-set-auth-policy policy): set and persist the host auth policy
    // (`"owner-only"`, `"tailnet-allowlist"`, or `"token"`).
    register_cmd!(
        reg,
        queue,
        "mux-host-set-auth-policy",
        (policy: String) => EditorCommand::MuxHostSetAuthPolicy(policy)
    );

    // (mux-host-set-allowlist csv): set and persist the comma-separated Tailnet
    // user allowlist (`"alice@ex.com,bob@ex.com:ro"`).
    register_cmd!(
        reg,
        queue,
        "mux-host-set-allowlist",
        (csv: String) => EditorCommand::MuxHostSetAllowlist(csv)
    );

    // (mux-host-set-buffer-shared name shared?): explicitly share or hide buffer `name`.
    register_cmd!(
        reg,
        queue,
        "mux-host-set-buffer-shared",
        (name: String, shared: bool) => EditorCommand::MuxHostSetBufferShared { name, shared }
    );

    // (mux-connect alias url token fingerprint): connect to a remote Macros mux
    // host under short alias `alias` (pass `#f` or `""` for optional token/fingerprint).
    register_cmd!(
        reg,
        queue,
        "mux-connect",
        (alias: String, url: String, token: SteelVal, fingerprint: SteelVal) => {
            EditorCommand::MuxConnect {
                alias,
                url,
                token: opt_str(&token),
                fingerprint: opt_str(&fingerprint),
                save: true,
            }
        }
    );

    // (mux-pair pair-uri alias): exchange a `macros+pair://...` URI for a
    // persistent host token, save it to `hosts.json`, and connect (`alias` may be `#f`/`""`).
    register_cmd!(
        reg,
        queue,
        "mux-pair",
        (pair_uri: String, alias: SteelVal) => EditorCommand::MuxPair {
            pair_uri,
            alias: opt_str(&alias),
        }
    );

    // (mux-disconnect alias): disconnect from remote host `alias`.
    register_cmd!(
        reg,
        queue,
        "mux-disconnect",
        (alias: String) => EditorCommand::MuxDisconnect(alias)
    );

    // (mux-remove-saved-host alias): forget a saved host entry from `hosts.json`.
    register_cmd!(
        reg,
        queue,
        "mux-remove-saved-host",
        (alias: String) => EditorCommand::MuxRemoveSavedHost(alias)
    );

    // (mux-focused-host) → active remote-focused host alias, or `""` in hybrid mode.
    {
        let shared = mux.clone();
        reg.register_fn("mux-focused-host", move || -> SteelVal {
            s(&shared.lock().unwrap().focused_host)
        });
    }

    // (mux-host-cwd alias) → remote host's reported working directory, or `""`.
    {
        let shared = mux.clone();
        reg.register_fn("mux-host-cwd", move |alias: String| -> SteelVal {
            let st = shared.lock().unwrap();
            let cwd = st
                .connected_hosts
                .iter()
                .find(|h| h.alias == alias)
                .map(|h| h.cwd.as_str())
                .unwrap_or("");
            s(cwd)
        });
    }

    // (mux-attach-launch?) → `#t` while launching a `macros --attach` session
    // (used by `session.scm` to skip local desktop restore/save).
    reg.register_fn("mux-attach-launch?", || -> SteelVal {
        b(crate::launch::is_mux_attach_launch())
    });

    // (mux-focus-host alias): enter remote-focused mode for `alias`, or pass `""`
    // to return to hybrid mode.
    register_cmd!(
        reg,
        queue,
        "mux-focus-host",
        (alias: String) => EditorCommand::MuxFocusHost(alias)
    );

    // (mux-open-remote-file alias path): ask remote host `alias` to open `path`
    // and switch to the remote buffer once it opens.
    register_cmd!(
        reg,
        queue,
        "mux-open-remote-file",
        (alias: String, path: String) => EditorCommand::MuxOpenRemoteFile { alias, path }
    );

    // (mux-open-remote-buffer alias remote-name): open or switch to remote buffer
    // `alias:remote-name` on connected host `alias`.
    register_cmd!(
        reg,
        queue,
        "mux-open-remote-buffer",
        (alias: String, remote_name: String) => EditorCommand::MuxOpenRemoteBuffer {
            alias,
            remote_name,
        }
    );

    // (mux-prompt-answer value): reply to a host-initiated remote prompt (`#f` cancels; `""` submits empty).
    register_cmd!(
        reg,
        queue,
        "mux-prompt-answer",
        (val: SteelVal) => EditorCommand::MuxPromptAnswer(prompt_opt_str(&val))
    );

    // (mux-set-config key value): update one field in `<state_dir>/mux/config.json`.
    register_cmd!(
        reg,
        queue,
        "mux-set-config",
        (key: String, value: String) => EditorCommand::MuxSetConfigField { key, value }
    );
}
