//! CLI entry point for headless daemon mode (`macros --serve`).

use super::*;

/// CLI entry point for `macros --serve [OPTIONS] [FILE...]`.
pub fn run_serve(args: &[String]) -> i32 {
    let state_dir = multiplexer_state_dir();
    let cfg = load_config(&state_dir);

    let mut transport_mode = cfg.transport;
    let mut hostname = cfg.hostname.clone();
    let mut port = cfg.local_https_port;
    let mut bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut auth_key: Option<String> = std::env::var("MACROS_TAILSCALE_AUTHKEY")
        .or_else(|_| std::env::var("TS_AUTHKEY"))
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut token: Option<String> = None;
    let mut ephemeral = cfg.ephemeral;
    let mut spawn_shell = false;
    let mut resize_policy = cfg.resize_policy;
    let mut files: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tailscale" => transport_mode = TransportMode::Tailnet,
            "--local-https" => transport_mode = TransportMode::LocalHttps,
            "--ephemeral" | "--multiplexer-ephemeral" => ephemeral = true,
            "--shell" | "--term" => spawn_shell = true,
            "--resize-policy" => match args.get(i + 1) {
                Some(v) => {
                    resize_policy = TerminalResizePolicy::parse(v);
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for --resize-policy");
                    return 2;
                }
            },
            "--name" | "--multiplexer-name" => match args.get(i + 1) {
                Some(v) => {
                    hostname = v.clone();
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for {}", args[i]);
                    return 2;
                }
            },
            "--port" => match args.get(i + 1).and_then(|s| s.parse::<u16>().ok()) {
                Some(v) => {
                    port = v;
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: invalid or missing value for --port");
                    return 2;
                }
            },
            "--bind" => match args.get(i + 1).and_then(|s| s.parse::<IpAddr>().ok()) {
                Some(v) => {
                    bind_addr = v;
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: invalid or missing value for --bind");
                    return 2;
                }
            },
            "--auth-key" => match args.get(i + 1) {
                Some(v) => {
                    auth_key = Some(v.clone());
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for --auth-key");
                    return 2;
                }
            },
            "--token" => match args.get(i + 1) {
                Some(v) => {
                    token = Some(v.clone());
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for --token");
                    return 2;
                }
            },
            "-h" | "--help" => {
                println!(
                    "Usage: macros --serve [--tailscale | --local-https] [--name <hostname>] \
                     [--port <port>] [--bind <ip>] [--auth-key <tskey>] [--token <token>] \
                     [--shell] [--resize-policy <active|smallest|host>] [--ephemeral] [FILE...]"
                );
                return 0;
            }
            a if !a.starts_with('-') => files.push(PathBuf::from(a)),
            _ => {}
        }
        i += 1;
    }

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into());
    let mut core = SessionCore::new(hostname.clone(), cwd);
    core.resize_policy = resize_policy;
    if !cfg.exclude_patterns.is_empty() {
        core.exclude_patterns = cfg.exclude_patterns.clone();
    }
    for f in &files {
        if let Err(e) = core.open_file(f) {
            eprintln!("macros --serve: warning: {e}");
        }
    }

    let core_arc = Arc::new(Mutex::new(core));
    let hub = Arc::new(MultiplexerHub::new());
    if spawn_shell
        && let Err(e) =
            SessionCore::spawn_terminal(&core_arc, &hub, "*terminal*".into(), None, 80, 24)
    {
        eprintln!("macros --serve: warning: failed to spawn shell terminal: {e}");
    }
    let shared_names: Vec<String> = {
        let core = core_arc.lock().unwrap();
        let mut names: Vec<String> = core
            .docs
            .values()
            .filter(|d| core.is_allowed(d))
            .map(|d| d.name.clone())
            .collect();
        names.sort();
        names
    };
    let backend: Arc<dyn MultiplexerBackend> = Arc::new(HeadlessMultiplexerBackend {
        core: core_arc,
        hub: hub.clone(),
    });

    let persist_dir = (!ephemeral).then(|| state_dir.clone());
    let paired_tokens = Arc::new(PairedTokenStore::load(persist_dir.clone()));

    let auth_handle: Arc<Mutex<AuthPolicy>>;
    let pairing_slot: Arc<Mutex<Option<Arc<crate::multiplexer::server::PairingStore>>>> =
        Arc::new(Mutex::new(None));
    let transport: Arc<dyn MultiplexerTransport> = match transport_mode {
        TransportMode::LocalHttps => {
            // Empty static token when `--token` isn't passed: paired device tokens in
            // `tokens.json` handle auth cleanly across restarts.
            let tok = token.unwrap_or_default();
            let tr = match LocalHttpsTransport::bind_with_state_dir(
                bind_addr,
                port,
                None,
                persist_dir.as_deref(),
            ) {
                Ok(t) => Arc::new(t),
                Err(e) => {
                    eprintln!("macros --serve: bind failed: {e}");
                    return 1;
                }
            };
            auth_handle = Arc::new(Mutex::new(AuthPolicy::Token {
                token: tok,
                level: AccessLevel::Owner,
            }));
            tr
        }
        TransportMode::Tailnet => {
            let policy = match cfg.auth_policy {
                AuthPolicyKind::Token => {
                    let tok = match token.or_else(|| random_hex(24).ok()) {
                        Some(t) => t,
                        None => {
                            eprintln!("macros --serve: OS CSPRNG failed while generating token");
                            return 1;
                        }
                    };
                    AuthPolicy::Token {
                        token: tok,
                        level: AccessLevel::Owner,
                    }
                }
                AuthPolicyKind::TailnetAllowlist => AuthPolicy::TailnetAllowlist {
                    owner_user_id: None,
                    host_is_tagged: false,
                    entries: cfg
                        .allowlist
                        .iter()
                        .map(|u| (u.clone(), AccessLevel::ReadWrite))
                        .collect(),
                    bearer_token: token,
                },
                AuthPolicyKind::OwnerOnly => AuthPolicy::OwnerOnly {
                    owner_user_id: None,
                    owner_login: None,
                    host_is_tagged: false,
                    bearer_token: token,
                },
            };
            auth_handle = Arc::new(Mutex::new(policy));
            let auth_for_owner = auth_handle.clone();
            let pairing_for_status = pairing_slot.clone();
            let auth_for_status = auth_handle.clone();
            Arc::new(TailnetTransport::start(TailnetConfig {
                hostname: hostname.clone(),
                control_url: cfg.control_url.clone(),
                auth_key,
                ephemeral,
                state_dir,
                open_browser_on_auth: false,
                on_owner: Some(Arc::new(move |uid, login, is_tagged| {
                    let mut guard = auth_for_owner.lock().unwrap();
                    match &mut *guard {
                        AuthPolicy::OwnerOnly {
                            owner_user_id,
                            owner_login,
                            host_is_tagged,
                            ..
                        } => {
                            *owner_user_id = uid;
                            *owner_login = login;
                            *host_is_tagged = is_tagged;
                        }
                        AuthPolicy::TailnetAllowlist {
                            owner_user_id,
                            host_is_tagged,
                            ..
                        } => {
                            *owner_user_id = uid;
                            *host_is_tagged = is_tagged;
                        }
                        AuthPolicy::Token { .. } => {}
                    }
                })),
                on_status: Some(Arc::new(move |st| match st {
                    TransportStatus::NeedsAuth { auth_url } => {
                        println!(
                            "Approve this Macros Tailscale device in your browser:\n  {auth_url}"
                        );
                    }
                    TransportStatus::NeedsHttpsEnabled {
                        admin_dns_url,
                        message,
                    } => {
                        eprintln!("{message}\n  {admin_dns_url}");
                    }
                    TransportStatus::Online { fqdn, base_url, .. } => {
                        println!("Macros headless multiplexer server online at {base_url}");
                        if let Some(store) = pairing_for_status.lock().unwrap().as_ref() {
                            let granted_token = match &*auth_for_status.lock().unwrap() {
                                AuthPolicy::Token { token, .. } => Some(token.clone()),
                                AuthPolicy::OwnerOnly { bearer_token, .. }
                                | AuthPolicy::TailnetAllowlist { bearer_token, .. } => {
                                    bearer_token.clone()
                                }
                            };
                            if let Ok(p) =
                                store.generate(&fqdn, None, granted_token, AccessLevel::Owner)
                            {
                                println!("Pairing URI: {}", p.uri);
                                println!("Pair Code:   {} (valid 5 min, single-use)", p.code);
                            }
                        }
                    }
                    TransportStatus::Error { message } => {
                        eprintln!("macros --serve: Tailscale error: {message}");
                    }
                    _ => {}
                })),
                ..Default::default()
            }))
        }
    };

    let server = MultiplexerServer::start_with_auth_and_tokens(
        transport.clone(),
        auth_handle,
        paired_tokens,
        backend,
        hub,
    );
    *pairing_slot.lock().unwrap() = Some(server.pairing().clone());
    if transport_mode == TransportMode::LocalHttps {
        if let Ok(pairing) = server.create_pairing(AccessLevel::Owner) {
            println!("Host:        {hostname}");
            println!("Buffers:     {}", shared_names.join(", "));
            println!("Endpoint:    https://{}", server.authority());
            println!("Pairing URI: {}", pairing.uri);
            println!("Pair Code:   {} (valid 5 min, single-use)", pairing.code);
            println!(
                "Connect:     macros --attach '{}'  (or M-x multiplexer -> a)",
                pairing.uri
            );
        }
    } else if let TransportStatus::Online { base_url, .. } = transport.status()
        && server.pairing().active().is_none()
        && let Ok(pairing) = server.create_pairing(AccessLevel::Owner)
    {
        println!("Macros headless multiplexer server online at {base_url}");
        println!("Pairing URI: {}", pairing.uri);
        println!("Pair Code:   {} (valid 5 min, single-use)", pairing.code);
    }

    // Block until Ctrl-C / SIGTERM cleanly stops the server.
    install_daemon_signal_handlers();
    while !DAEMON_STOP.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(250));
    }
    server.stop("daemon shutting down");
    0
}
