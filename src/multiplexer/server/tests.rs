use std::net::{IpAddr, Ipv4Addr, TcpStream};

use rustls::StreamOwned;
use rustls::pki_types::ServerName;

use super::*;
use crate::multiplexer::BufferKind;
use crate::multiplexer::ot::{RevisionLog, apply_edits_to_string};
use crate::multiplexer::protocol::{ByteEdit, DecorationState, TextMeta};
use crate::multiplexer::transport::local_https::{LocalHttpsTransport, client_tls_config};

struct MockBackend {
    hub: Arc<MultiplexerHub>,
    doc: Mutex<(String, RevisionLog)>,
    blobs: HashMap<String, Vec<u8>>,
    term_inputs: Mutex<Vec<(BufferId, Vec<u8>)>>,
    term_pastes: Mutex<Vec<(BufferId, String)>>,
    uploads_dir: Option<std::path::PathBuf>,
}

impl MultiplexerBackend for MockBackend {
    fn session_id(&self) -> String {
        "sess-1".into()
    }
    fn host_name(&self) -> String {
        "test-host".into()
    }
    fn cwd(&self) -> String {
        "/work".into()
    }
    fn list_buffers(&self) -> Vec<BufferSummary> {
        let (text, log) = &*self.doc.lock().unwrap();
        vec![BufferSummary {
            buf_id: 1,
            name: "main.rs".into(),
            kind: BufferKind::Text,
            path: Some("/work/main.rs".into()),
            major_mode: "rust".into(),
            modified: false,
            read_only: false,
            rev: log.current_rev(),
            special_mode: None,
            size_hint: text.len(),
            command_running: false,
            has_unread: false,
        }]
    }
    fn subscribe(
        &self,
        _client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        _viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        if buf_id != 1 {
            return Err((ErrorCode::BufferNotFound, "no such buffer".into()));
        }
        let (text, log) = &*self.doc.lock().unwrap();
        if let Some(since) = last_seen_rev
            && let Some(deltas) = log.deltas_since(since)
        {
            return Ok(deltas
                .into_iter()
                .map(|d| ServerMsg::TextDelta {
                    buf_id: 1,
                    rev: d.rev,
                    origin_client: d.origin_client,
                    ack_client_op: None,
                    edits: d.edits.clone(),
                })
                .collect());
        }
        Ok(vec![ServerMsg::TextSnapshot {
            buf_id: 1,
            rev: log.current_rev(),
            text: text.clone(),
            meta: Box::new(TextMeta {
                name: "main.rs".into(),
                major_mode: "rust".into(),
                ..Default::default()
            }),
            decorations: Box::new(DecorationState::default()),
        }])
    }
    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        if buf_id != 1 {
            return Err((ErrorCode::BufferNotFound, "no such buffer".into()));
        }
        let (text, _) = &*self.doc.lock().unwrap();
        let b = text.as_bytes();
        let s = offset.min(b.len());
        let e = (s + len).min(b.len());
        Ok((b[s..e].to_vec(), b.len()))
    }
    fn read_blob(&self, sha256: &str) -> Option<Vec<u8>> {
        self.blobs.get(sha256).cloned()
    }
    fn stage_upload(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        if let Some(dir) = &self.uploads_dir {
            stage_upload_in_dir(dir, filename, bytes)
        } else {
            Err((ErrorCode::Internal, "no upload dir configured".into()))
        }
    }
    fn handle_client_msg(
        &self,
        client_id: ClientId,
        _perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        match msg {
            ClientMsg::TermPaste { buf_id, text } => {
                self.term_pastes.lock().unwrap().push((buf_id, text));
            }
            ClientMsg::TextEdit {
                buf_id: 1,
                base_rev,
                client_op_id,
                edits,
            } => {
                let mut guard = self.doc.lock().unwrap();
                let Some(rebased) = guard.1.rebase_edits(base_rev, &edits, client_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ResyncRequired,
                        message: "stale base_rev".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let (applied, inv) = apply_edits_to_string(&mut guard.0, &rebased);
                let rev = guard.1.push(client_id, applied.clone(), inv);
                drop(guard);
                self.hub.broadcast_to_subscribers(
                    1,
                    ServerMsg::TextDelta {
                        buf_id: 1,
                        rev,
                        origin_client: client_id,
                        ack_client_op: Some(client_op_id),
                        edits: applied,
                    },
                );
            }
            _ => {}
        }
        Vec::new()
    }
    fn handle_term_input(
        &self,
        _client_id: ClientId,
        _perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    ) {
        self.term_inputs
            .lock()
            .unwrap()
            .push((buf_id, bytes.to_vec()));
    }
    fn on_client_disconnected(&self, _client_id: ClientId) {}
    fn log(&self, _line: String) {}
}

fn tls_request(addr: std::net::SocketAddr, fp: &str, raw_req: &str) -> String {
    let cfg = client_tls_config(Some(fp)).unwrap();
    let sock = TcpStream::connect(addr).unwrap();
    let conn =
        rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
    let mut s = StreamOwned::new(conn, sock);
    s.write_all(raw_req.as_bytes()).unwrap();
    s.flush().unwrap();
    let mut resp = String::new();
    let _ = s.read_to_string(&mut resp);
    resp
}

#[test]
fn loopback_https_pairing_rest_and_ws_multiplexing_end_to_end() {
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();
    let hub = Arc::new(MultiplexerHub::new());
    let blob_sha = "a".repeat(64);
    let mut blobs = HashMap::new();
    blobs.insert(blob_sha.clone(), b"PNGDATA".to_vec());
    let backend = Arc::new(MockBackend {
        hub: hub.clone(),
        doc: Mutex::new(("hello world".into(), RevisionLog::new(0))),
        blobs,
        term_inputs: Mutex::new(Vec::new()),
        term_pastes: Mutex::new(Vec::new()),
        uploads_dir: None,
    });
    let server = MultiplexerServer::start(
        transport,
        AuthPolicy::Token {
            token: "tok-secret".into(),
            level: AccessLevel::Owner,
        },
        backend.clone(),
        hub.clone(),
    );

    // 1. /v1/health succeeds without auth.
    let health = tls_request(
        addr,
        &fp,
        "GET /v1/health HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");

    // 2. /v1/buffers rejects unauthenticated requests.
    let unauth = tls_request(
        addr,
        &fp,
        "GET /v1/buffers HTTP/1.1\r\nHost: localhost\r\n\r\n",
    );
    assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");

    // 3. Pairing code exchange works once and rejects replay.
    let pairing = server.create_pairing(AccessLevel::Owner).unwrap();
    let pair_body = serde_json::json!({
        "code": pairing.code,
        "client_name": "laptop",
    })
    .to_string();
    let pair_req = format!(
        "POST /v1/pair/exchange HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
        pair_body.len(),
        pair_body
    );
    let pair_resp = tls_request(addr, &fp, &pair_req);
    assert!(pair_resp.starts_with("HTTP/1.1 200 OK"), "{pair_resp}");
    let pair_json = pair_resp.split("\r\n\r\n").nth(1).unwrap();
    let exchanged: PairExchangeResponse = serde_json::from_str(pair_json).unwrap();
    let issued_tok = exchanged.token.expect("issued per-device token");
    assert!(!issued_tok.is_empty());
    assert_eq!(server.paired_tokens().list().len(), 1);
    // Replaying the same single-use code is refused!
    let pair_replay = tls_request(addr, &fp, &pair_req);
    assert!(pair_replay.starts_with("HTTP/1.1 403"), "{pair_replay}");

    // 4. Blob fetch & ranged buffer byte fetch work with the issued per-device token.
    let blob_resp = tls_request(
        addr,
        &fp,
        &format!(
            "GET /v1/blobs/{blob_sha} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {issued_tok}\r\n\r\n"
        ),
    );
    assert!(blob_resp.ends_with("PNGDATA"), "{blob_resp}");

    let range_resp = tls_request(
        addr,
        &fp,
        &format!(
            "GET /v1/buffers/1/bytes?offset=6&len=5 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {issued_tok}\r\n\r\n"
        ),
    );
    assert!(range_resp.ends_with("world"), "{range_resp}");

    // 5. Connect over TLS WebSocket to /v1/multiplexer, subscribe, edit, send binary PTY input.
    let cfg = client_tls_config(Some(&fp)).unwrap();
    let sock = TcpStream::connect(addr).unwrap();
    let conn =
        rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
    let tls = StreamOwned::new(conn, sock);
    let mut ws = ws::client_with_config(
        &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
        &[("Authorization", "Bearer tok-secret")],
        tls,
        None,
    )
    .unwrap();

    let hello = serde_json::to_string(&ClientMsg::Hello {
        protocol_min: 1,
        protocol_max: 1,
        client_name: "client-a".into(),
        capabilities: vec!["deflate".into()],
    })
    .unwrap();
    ws.send(Message::Text(hello)).unwrap();

    let msg1 = ws.read().unwrap();
    let welcome: ServerMsg = serde_json::from_str(msg1.to_text().unwrap()).unwrap();
    assert!(matches!(welcome, ServerMsg::Welcome { client_id: 1, .. }));

    // Subscribe to buffer 1.
    let sub = serde_json::to_string(&ClientMsg::Subscribe {
        buf_id: 1,
        last_seen_rev: None,
        viewport: None,
    })
    .unwrap();
    ws.send(Message::Text(sub)).unwrap();
    let snap: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
    assert!(matches!(
        snap,
        ServerMsg::TextSnapshot { buf_id: 1, rev: 0, ref text, .. } if text == "hello world"
    ));

    // Send a TextEdit and receive the acked TextDelta.
    let edit = serde_json::to_string(&ClientMsg::TextEdit {
        buf_id: 1,
        base_rev: 0,
        client_op_id: 7,
        edits: vec![ByteEdit::new(11, 11, "!")],
    })
    .unwrap();
    ws.send(Message::Text(edit)).unwrap();
    let delta: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
    assert!(matches!(
        delta,
        ServerMsg::TextDelta {
            buf_id: 1,
            rev: 1,
            ack_client_op: Some(7),
            ..
        }
    ));
    assert_eq!(backend.doc.lock().unwrap().0, "hello world!");

    // Send raw binary PTY input frame.
    let bin = super::super::protocol::encode_binary_frame(BIN_TAG_TERM_INPUT, 9, b"ls\r");
    ws.send(Message::Binary(bin)).unwrap();
    let ping = serde_json::to_string(&ClientMsg::Ping { seq: 42 }).unwrap();
    ws.send(Message::Text(ping)).unwrap();
    let pong: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(pong, ServerMsg::Pong { seq: 42 });
    assert_eq!(
        backend.term_inputs.lock().unwrap().as_slice(),
        &[(9, b"ls\r".to_vec())]
    );

    let _ = ws.close();
    server.stop("test done");
}

#[test]
fn upload_filename_sanitization_and_percent_decoding() {
    assert_eq!(sanitize_upload_filename("photo.png"), "photo.png");
    assert_eq!(
        sanitize_upload_filename("Screenshot 2026-12-25.png"),
        "Screenshot 2026-12-25.png"
    );
    assert_eq!(sanitize_upload_filename("../../etc/passwd"), "passwd");
    assert_eq!(
        sanitize_upload_filename(r"C:\Users\me\report.pdf"),
        "report.pdf"
    );
    assert_eq!(sanitize_upload_filename(""), "upload");
    assert_eq!(sanitize_upload_filename("."), "upload");
    assert_eq!(sanitize_upload_filename(".."), "upload");
    assert_eq!(sanitize_upload_filename("///"), "upload");
    assert_eq!(sanitize_upload_filename("a\0b\nc:d?.txt"), "abc_d_.txt");

    let long_name = format!("{}.png", "a".repeat(200));
    let sanitized = sanitize_upload_filename(&long_name);
    assert!(sanitized.len() <= 120);
    assert!(sanitized.ends_with(".png"), "{sanitized}");

    assert_eq!(
        percent_decode_utf8("Screenshot%202026%20a+b%20r%C3%A9sum%C3%A9.png"),
        "Screenshot 2026 a+b résumé.png"
    );
}

#[test]
fn upload_endpoint_stages_files_and_enforces_permissions_and_limits() {
    let tmp = std::env::temp_dir().join(format!(
        "macros-mux-upload-test-{}-{}",
        std::process::id(),
        random_hex(6).unwrap()
    ));
    let uploads_dir = tmp.join("uploads");
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();
    let base_url = format!("https://127.0.0.1:{}", addr.port());

    let hub = Arc::new(MultiplexerHub::new());
    let backend = Arc::new(MockBackend {
        hub: hub.clone(),
        doc: Mutex::new(("hello".into(), RevisionLog::new(0))),
        blobs: HashMap::new(),
        term_inputs: Mutex::new(Vec::new()),
        term_pastes: Mutex::new(Vec::new()),
        uploads_dir: Some(uploads_dir.clone()),
    });
    let tokens = Arc::new(PairedTokenStore::load(None));
    let (_, ro_token) = tokens.issue("ro-viewer", AccessLevel::ReadOnly).unwrap();
    let server = MultiplexerServer::start_with_auth_and_tokens(
        transport,
        Arc::new(Mutex::new(AuthPolicy::Token {
            token: "rw-secret".into(),
            level: AccessLevel::Owner,
        })),
        tokens,
        backend.clone(),
        hub,
    );

    // 1. Authenticated owner upload succeeds, verifies SHA-256, and preserves filename.
    let payload = b"\x89PNG\r\n\x1a\nfake-image-bytes";
    let uploaded = crate::multiplexer::client::upload_file(
        &base_url,
        Some("rw-secret"),
        Some(&fp),
        "Screenshot 2026-12-25.png",
        payload,
    )
    .expect("upload should succeed");
    assert_eq!(uploaded.size, payload.len());
    let staged_path = std::path::PathBuf::from(&uploaded.path);
    assert!(staged_path.exists());
    assert_eq!(std::fs::read(&staged_path).unwrap(), payload);
    assert_eq!(
        staged_path.file_name().and_then(|n| n.to_str()),
        Some("Screenshot 2026-12-25.png")
    );
    let canon_root = std::fs::canonicalize(&uploads_dir).unwrap();
    assert!(staged_path.starts_with(&canon_root));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&staged_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. Path traversal filename is confined inside the staging directory.
    let trav = crate::multiplexer::client::upload_file(
        &base_url,
        Some("rw-secret"),
        Some(&fp),
        "../../escape.txt",
        b"safe",
    )
    .expect("sanitized upload should succeed");
    let trav_path = std::path::PathBuf::from(&trav.path);
    assert!(trav_path.starts_with(&canon_root));
    assert_eq!(
        trav_path.file_name().and_then(|n| n.to_str()),
        Some("escape.txt")
    );

    // 3. Read-only peer is denied (403 Forbidden).
    let ro_err = crate::multiplexer::client::upload_file(
        &base_url,
        Some(&ro_token),
        Some(&fp),
        "nope.txt",
        b"blocked",
    )
    .unwrap_err();
    assert!(ro_err.contains("403"), "{ro_err}");

    // 4. Unauthenticated upload is denied (401 Unauthorized).
    let unauth_resp = tls_request(
        addr,
        &fp,
        "POST /v1/uploads?filename=a.txt HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\nhi",
    );
    assert!(unauth_resp.starts_with("HTTP/1.1 401"), "{unauth_resp}");

    // 5. Browser Origin header is rejected (CSRF protection).
    let origin_resp = tls_request(
        addr,
        &fp,
        "POST /v1/uploads?filename=a.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer rw-secret\r\nOrigin: https://evil.example\r\nContent-Length: 2\r\n\r\nhi",
    );
    assert!(origin_resp.starts_with("HTTP/1.1 403"), "{origin_resp}");

    // 6. Oversized Content-Length gets 413 Payload Too Large.
    let huge_len = MAX_UPLOAD_BYTES + 1;
    let huge_resp = tls_request(
        addr,
        &fp,
        &format!(
            "POST /v1/uploads?filename=big.bin HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer rw-secret\r\nContent-Length: {huge_len}\r\n\r\n"
        ),
    );
    assert!(huge_resp.starts_with("HTTP/1.1 413"), "{huge_resp}");

    // 7. TermPaste enforces can_edit (denied for read-only, delivered for owner).
    let cfg = client_tls_config(Some(&fp)).unwrap();
    let connect_ws = |tok: &str| {
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg.clone(), ServerName::try_from("localhost").unwrap())
                .unwrap();
        let tls = StreamOwned::new(conn, sock);
        let mut ws = ws::client_with_config(
            &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
            &[("Authorization", &format!("Bearer {tok}"))],
            tls,
            None,
        )
        .unwrap();
        let hello = serde_json::to_string(&ClientMsg::Hello {
            protocol_min: 1,
            protocol_max: 1,
            client_name: "c".into(),
            capabilities: vec![],
        })
        .unwrap();
        ws.send(Message::Text(hello)).unwrap();
        let _ = ws.read().unwrap(); // Welcome
        ws
    };

    let mut ro_ws = connect_ws(&ro_token);
    ro_ws
        .send(Message::Text(
            serde_json::to_string(&ClientMsg::TermPaste {
                buf_id: 9,
                text: "/tmp/file.png".into(),
            })
            .unwrap(),
        ))
        .unwrap();
    let ro_reply: ServerMsg =
        serde_json::from_str(ro_ws.read().unwrap().to_text().unwrap()).unwrap();
    assert!(matches!(
        ro_reply,
        ServerMsg::Error {
            code: ErrorCode::Forbidden,
            ..
        }
    ));
    let _ = ro_ws.close();

    let mut rw_ws = connect_ws("rw-secret");
    rw_ws
        .send(Message::Text(
            serde_json::to_string(&ClientMsg::TermPaste {
                buf_id: 9,
                text: uploaded.path.clone(),
            })
            .unwrap(),
        ))
        .unwrap();
    rw_ws
        .send(Message::Text(
            serde_json::to_string(&ClientMsg::Ping { seq: 1 }).unwrap(),
        ))
        .unwrap();
    let pong: ServerMsg = serde_json::from_str(rw_ws.read().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(pong, ServerMsg::Pong { seq: 1 });
    assert_eq!(
        backend.term_pastes.lock().unwrap().as_slice(),
        &[(9, uploaded.path)]
    );

    let _ = rw_ws.close();
    server.stop("test done");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn outbox_coalesces_theme_and_preserves_highlight_order_after_text_delta() {
    let outbox = ClientOutbox::new();
    let make_theme = |name: &str| ServerMsg::ThemePalette {
        theme: Box::new(WireThemePalette {
            name: Some(name.into()),
            is_dark: true,
            background: "#18181a".into(),
            foreground: "#d8dee9".into(),
            faces: HashMap::new(),
        }),
    };

    assert!(outbox.try_push(make_theme("macros-dark")));
    assert!(outbox.try_push(make_theme("macros-light")));

    // Push SyntaxHighlights(rev=1), then TextDelta(rev=2), then SyntaxHighlights(rev=2).
    // Coalescing must move SyntaxHighlights(rev=2) to the tail AFTER TextDelta(rev=2).
    assert!(outbox.try_push(ServerMsg::SyntaxHighlights {
        buf_id: 1,
        rev: 1,
        range_start: 0,
        range_end: 10,
        spans: vec![],
        language: Some("rust".into()),
    }));
    assert!(outbox.try_push(ServerMsg::TextDelta {
        buf_id: 1,
        rev: 2,
        origin_client: 0,
        ack_client_op: None,
        edits: vec![],
    }));
    assert!(outbox.try_push(ServerMsg::SyntaxHighlights {
        buf_id: 1,
        rev: 2,
        range_start: 0,
        range_end: 15,
        spans: vec![],
        language: Some("rust".into()),
    }));

    let (batch, _, _) = outbox.drain_batch();
    assert_eq!(batch.len(), 3);
    assert!(matches!(
        &batch[0],
        ServerMsg::ThemePalette { theme } if theme.name.as_deref() == Some("macros-light")
    ));
    assert!(matches!(&batch[1], ServerMsg::TextDelta { rev: 2, .. }));
    assert!(matches!(
        &batch[2],
        ServerMsg::SyntaxHighlights {
            rev: 2,
            range_end: 15,
            ..
        }
    ));
}

#[test]
fn hub_gates_syntax_highlights_and_theme_by_client_capabilities() {
    let hub = MultiplexerHub::new();
    let owner = PeerPermissions::for_level(AccessLevel::Owner);
    let (ios_id, ios_outbox) = hub
        .register_client_with_token(
            "ios".into(),
            "ios".into(),
            owner.clone(),
            None,
            ClientCaps {
                allow_syntax_highlights: true,
                allow_theme: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (desktop_id, desktop_outbox) = hub
        .register_client_with_token(
            "desktop".into(),
            "desktop".into(),
            owner,
            None,
            ClientCaps {
                allow_tab_groups: true,
                ..Default::default()
            },
        )
        .unwrap();

    hub.set_subscribed(ios_id, 42, true);
    hub.set_subscribed(desktop_id, 42, true);

    assert!(hub.client_allows_syntax_highlights(ios_id));
    assert!(!hub.client_allows_syntax_highlights(desktop_id));
    assert!(hub.has_syntax_highlight_subscribers(42));
    assert!(!hub.has_syntax_highlight_subscribers(99));
    assert!(hub.has_theme_subscribers());

    hub.broadcast_syntax_highlights(
        42,
        ServerMsg::SyntaxHighlights {
            buf_id: 42,
            rev: 1,
            range_start: 0,
            range_end: 10,
            spans: vec![],
            language: Some("rust".into()),
        },
    );
    hub.broadcast_theme(WireThemePalette {
        name: Some("macros-dark".into()),
        is_dark: true,
        background: "#18181a".into(),
        foreground: "#d8dee9".into(),
        faces: HashMap::new(),
    });

    let (ios_msgs, _, _) = ios_outbox.drain_batch();
    let (desktop_msgs, _, _) = desktop_outbox.drain_batch();
    assert_eq!(ios_msgs.len(), 2);
    assert!(matches!(ios_msgs[0], ServerMsg::SyntaxHighlights { .. }));
    assert!(matches!(ios_msgs[1], ServerMsg::ThemePalette { .. }));
    assert!(
        desktop_msgs.is_empty(),
        "desktop client must not receive highlight/theme frames without opting in"
    );
}

#[test]
fn hub_suspend_pauses_broadcasts_and_gates_term_notifications() {
    let hub = MultiplexerHub::new();
    let owner = PeerPermissions::for_level(AccessLevel::Owner);
    let (ios_id, ios_outbox) = hub
        .register_client_with_token(
            "ios-duo".into(),
            "ios-duo".into(),
            owner.clone(),
            None,
            ClientCaps {
                allow_syntax_highlights: true,
                allow_theme: true,
                allow_term_notifications: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (desktop_id, desktop_outbox) = hub
        .register_client_with_token(
            "desktop".into(),
            "desktop".into(),
            owner,
            None,
            ClientCaps::default(),
        )
        .unwrap();

    hub.set_subscribed(ios_id, 10, true);
    hub.set_subscribed(ios_id, 2, true);
    hub.set_subscribed(desktop_id, 10, true);

    // Active iOS receives TermNotification; desktop does not.
    assert!(hub.has_term_notification_subscribers());
    hub.broadcast_term_notification(ServerMsg::TermNotification {
        buf_id: 99,
        title: "*build*".into(),
        body: "cargo test — ✓".into(),
        exit_code: Some(0),
        bell: false,
        command_running: false,
        kind: Some(crate::multiplexer::protocol::WireTermNotificationKind::CommandFinished),
        notif_id: None,
        duration_ms: Some(15_000),
        urgency: None,
    });
    assert_eq!(ios_outbox.drain_batch().0.len(), 1);
    assert!(desktop_outbox.drain_batch().0.is_empty());

    // Suspending iOS suppresses broadcasts to iOS while desktop still receives them.
    let subs_on_suspend = hub.set_suspended(ios_id, true);
    assert_eq!(subs_on_suspend, vec![2, 10]);
    assert!(!hub.has_term_notification_subscribers());
    assert!(!hub.has_syntax_highlight_subscribers(10));

    hub.broadcast_to_subscribers(
        10,
        ServerMsg::TextDelta {
            buf_id: 10,
            rev: 1,
            origin_client: 0,
            ack_client_op: None,
            edits: vec![],
        },
    );
    hub.broadcast_term_notification(ServerMsg::TermNotification {
        buf_id: 99,
        title: "*build*".into(),
        body: "bg".into(),
        exit_code: None,
        bell: true,
        command_running: false,
        kind: Some(crate::multiplexer::protocol::WireTermNotificationKind::Bell),
        notif_id: None,
        duration_ms: None,
        urgency: None,
    });
    assert!(ios_outbox.drain_batch().0.is_empty());
    assert_eq!(desktop_outbox.drain_batch().0.len(), 1);

    // Resuming returns sorted subscriptions and re-enables broadcasts.
    let subs_on_resume = hub.set_suspended(ios_id, false);
    assert_eq!(subs_on_resume, vec![2, 10]);
    assert!(hub.has_term_notification_subscribers());
    assert!(hub.has_syntax_highlight_subscribers(10));
}
