//! RFC 6455 WebSocket session pump and client-message dispatch for
//! [`super::MultiplexerServer`].

use super::http::PrefixedStream;
use super::*;

pub(super) fn serve_websocket(
    mut ws: WebSocket<PrefixedStream>,
    peer: PeerIdentity,
    perms: PeerPermissions,
    paired_token_id: Option<String>,
    backend: Arc<dyn MultiplexerBackend>,
    hub: Arc<MultiplexerHub>,
    stop: Arc<AtomicBool>,
) {
    // Expect `Hello` within 10s.
    let _ = ws
        .get_ref()
        .inner
        .set_read_timeout(Some(Duration::from_secs(10)));
    let (client_name, caps) = match ws.read() {
        Ok(Message::Text(txt)) => match serde_json::from_str::<ClientMsg>(&txt) {
            Ok(ClientMsg::Hello {
                protocol_min,
                protocol_max,
                client_name,
                capabilities,
            }) => {
                if protocol_max < PROTOCOL_MIN_VERSION || protocol_min > PROTOCOL_VERSION {
                    let err = ServerMsg::Error {
                        code: ErrorCode::ProtocolMismatch,
                        message: format!(
                            "host speaks v{PROTOCOL_MIN_VERSION}..=v{PROTOCOL_VERSION}, client asked v{protocol_min}..=v{protocol_max}"
                        ),
                        client_op_id: None,
                    };
                    if let Ok(m) = encode_server_ws_message(&err, false) {
                        let _ = ws.send(m);
                    }
                    let _ = ws.close();
                    return;
                }
                let caps = ClientCaps {
                    allow_deflate: capabilities.iter().any(|c| c == "deflate"),
                    allow_tab_groups: capabilities.iter().any(|c| c == "tab_groups"),
                    allow_syntax_highlights: capabilities.iter().any(|c| c == "syntax_highlights"),
                    allow_theme: capabilities.iter().any(|c| c == "theme"),
                    allow_term_notifications: capabilities
                        .iter()
                        .any(|c| c == "term_notifications"),
                };
                (client_name, caps)
            }
            _ => {
                let _ = ws.close();
                return;
            }
        },
        _ => return,
    };

    let allow_deflate = caps.allow_deflate;
    let allow_theme = caps.allow_theme;
    let Ok((client_id, outbox)) = hub.register_client_with_token(
        client_name.clone(),
        peer.display_label(),
        perms.clone(),
        paired_token_id,
        caps,
    ) else {
        let err = ServerMsg::Error {
            code: ErrorCode::Forbidden,
            message: "max client limit reached".into(),
            client_op_id: None,
        };
        if let Ok(m) = encode_server_ws_message(&err, false) {
            let _ = ws.send(m);
        }
        let _ = ws.close();
        return;
    };

    backend.log(format!(
        "client #{client_id} connected: {client_name} ({})",
        peer.display_label()
    ));
    backend.on_status_changed();

    let welcome = ServerMsg::Welcome {
        protocol: PROTOCOL_VERSION,
        capabilities: backend.capabilities(),
        session_id: backend.session_id(),
        host: backend.host_name(),
        cwd: backend.cwd(),
        client_id,
        policy: perms.clone(),
    };
    let _ = outbox.try_push(welcome);
    if allow_theme && let Some(theme) = backend.theme_palette() {
        let _ = outbox.try_push(ServerMsg::ThemePalette {
            theme: Box::new(theme),
        });
    }

    // Short read timeout lets one connection thread smoothly interleave inbound
    // reads and outbound `ClientOutbox` flushes without splitting the TLS stream.
    let _ = ws
        .get_ref()
        .inner
        .set_read_timeout(Some(Duration::from_millis(20)));
    let _ = ws
        .get_ref()
        .inner
        .set_write_timeout(Some(Duration::from_secs(10)));

    let mut last_ping = Instant::now();
    loop {
        // 1. Drain outbound queue first.
        let (batch, closed, slow) = outbox.drain_batch();
        for msg in batch {
            match encode_server_ws_message(&msg, allow_deflate) {
                Ok(frame) => {
                    if ws.send(frame).is_err() {
                        hub.remove_client(client_id);
                        backend.on_client_disconnected(client_id);
                        backend.on_status_changed();
                        return;
                    }
                }
                Err(e) => {
                    backend.log(format!(
                        "encode ServerMsg failed for client #{client_id}: {e}"
                    ));
                }
            }
        }
        if slow {
            let err = ServerMsg::Error {
                code: ErrorCode::SlowConsumer,
                message: "outbound queue overflowed; please reconnect and resync".into(),
                client_op_id: None,
            };
            if let Ok(m) = encode_server_ws_message(&err, false) {
                let _ = ws.send(m);
            }
            let _ = ws.close();
            break;
        }
        if closed || stop.load(Ordering::Relaxed) {
            let _ = ws.close();
            break;
        }
        if last_ping.elapsed() >= Duration::from_secs(20) {
            if ws.send(Message::Ping(Vec::new())).is_err() {
                break;
            }
            last_ping = Instant::now();
        }

        // 2. Poll inbound frame.
        match ws.read() {
            Ok(Message::Text(txt)) => {
                if txt.len() > MAX_EDIT_BYTES + (64 << 10) {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: "message exceeds 16 MiB limit".into(),
                        client_op_id: None,
                    });
                    continue;
                }
                match serde_json::from_str::<ClientMsg>(&txt) {
                    Ok(msg) => dispatch_client_msg(client_id, &perms, msg, &backend, &hub, &outbox),
                    Err(e) => {
                        let _ = outbox.try_push(ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: format!("invalid json: {e}"),
                            client_op_id: None,
                        });
                    }
                }
            }
            Ok(Message::Binary(bin)) => match decode_binary_frame(&bin) {
                Ok((BIN_TAG_TERM_INPUT, buf_id, payload)) => {
                    if !perms.can_edit {
                        let _ = outbox.try_push(ServerMsg::Error {
                            code: ErrorCode::Forbidden,
                            message: "read-only client cannot send terminal input".into(),
                            client_op_id: None,
                        });
                    } else {
                        backend.handle_term_input(client_id, &perms, buf_id, payload);
                    }
                }
                Ok((tag, _, _)) => {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("unsupported binary frame tag 0x{tag:02x}"),
                        client_op_id: None,
                    });
                }
                Err(e) => {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: e,
                        client_op_id: None,
                    });
                }
            },
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                // Normal poll tick — loop back to drain outbox.
            }
            Err(_) => break,
        }
    }

    hub.remove_client(client_id);
    backend.on_client_disconnected(client_id);
    backend.on_status_changed();
    backend.log(format!("client #{client_id} disconnected"));
}

fn subscribe_one(
    client_id: ClientId,
    buf_id: BufferId,
    last_seen_rev: Option<u64>,
    viewport: Option<ViewportHint>,
    backend: &Arc<dyn MultiplexerBackend>,
    hub: &Arc<MultiplexerHub>,
    outbox: &Arc<ClientOutbox>,
) {
    // Subscribe before snapshotting so concurrent broadcasts are never missed.
    hub.set_subscribed(client_id, buf_id, true);
    match backend.subscribe(client_id, buf_id, last_seen_rev, viewport.clone()) {
        Ok(mut replies) => {
            // Fall back to a single full snapshot if catchup deltas would crowd the outbox.
            if last_seen_rev.is_some()
                && replies.len() > CLIENT_QUEUE_CAP / 2
                && let Ok(full) = backend.subscribe(client_id, buf_id, None, viewport)
            {
                replies = full;
            }
            for r in replies {
                let _ = outbox.try_push(r);
            }
        }
        Err((code, message)) => {
            hub.set_subscribed(client_id, buf_id, false);
            let _ = outbox.try_push(ServerMsg::Error {
                code,
                message,
                client_op_id: None,
            });
        }
    }
}

fn dispatch_client_msg(
    client_id: ClientId,
    perms: &PeerPermissions,
    msg: ClientMsg,
    backend: &Arc<dyn MultiplexerBackend>,
    hub: &Arc<MultiplexerHub>,
    outbox: &Arc<ClientOutbox>,
) {
    match msg {
        ClientMsg::Ping { seq } => {
            let _ = outbox.try_push(ServerMsg::Pong { seq });
        }
        ClientMsg::ListBuffers => {
            let (buffers, tab_groups) = backend.list_buffers_and_tab_groups();
            let _ = outbox.try_push(ServerMsg::BufferList {
                buffers,
                tab_groups,
            });
        }
        ClientMsg::Subscribe {
            buf_id,
            last_seen_rev,
            viewport,
        } => {
            subscribe_one(
                client_id,
                buf_id,
                last_seen_rev,
                viewport,
                backend,
                hub,
                outbox,
            );
        }
        ClientMsg::BatchSubscribe { buffers } => {
            for item in buffers.into_iter().take(64) {
                subscribe_one(
                    client_id,
                    item.buf_id,
                    item.last_seen_rev,
                    item.viewport,
                    backend,
                    hub,
                    outbox,
                );
            }
        }
        ClientMsg::Unsubscribe { buf_id } => {
            hub.set_subscribed(client_id, buf_id, false);
            backend.on_client_unsubscribed(client_id, buf_id);
        }
        ClientMsg::Suspend => {
            hub.set_suspended(client_id, true);
            backend.on_client_suspended(client_id);
        }
        ClientMsg::Resume => {
            let subs = hub.set_suspended(client_id, false);
            for buf_id in subs {
                match backend.subscribe(client_id, buf_id, None, None) {
                    Ok(replies) => {
                        for r in replies {
                            let _ = outbox.try_push(r);
                        }
                    }
                    Err((ErrorCode::BufferNotFound | ErrorCode::Forbidden, _)) => {
                        hub.set_subscribed(client_id, buf_id, false);
                    }
                    Err((code, message)) => {
                        let _ = outbox.try_push(ServerMsg::Error {
                            code,
                            message,
                            client_op_id: None,
                        });
                    }
                }
            }
        }
        ClientMsg::Presence { buf_id, cursor } => {
            hub.update_presence(client_id, buf_id, cursor);
        }
        other => {
            // Enforce edit/command permissions uniformly before reaching backend.
            let denied = match &other {
                ClientMsg::TextEdit { .. }
                | ClientMsg::TextUndo { .. }
                | ClientMsg::GridOp { .. }
                | ClientMsg::HexEdit { .. }
                | ClientMsg::TermResize { .. }
                | ClientMsg::TermPaste { .. }
                | ClientMsg::TermMouse { .. }
                | ClientMsg::TermFocus { .. }
                | ClientMsg::SpawnTerminal { .. }
                | ClientMsg::BufferScroll { .. }
                | ClientMsg::SplitPane { .. }
                | ClientMsg::ClosePane { .. }
                | ClientMsg::NewTabGroup { .. }
                | ClientMsg::CloseTabGroup { .. }
                | ClientMsg::PromptResponse { .. }
                | ClientMsg::TransientInvoke { .. }
                | ClientMsg::TransientDismiss { .. }
                | ClientMsg::KillBuffer { .. }
                | ClientMsg::RenameBuffer { .. } => !perms.can_edit,
                ClientMsg::LspRequest {
                    kind: crate::multiplexer::protocol::RemoteLspKind::Rename { .. },
                    ..
                } => !perms.can_edit,
                ClientMsg::SpecialAction {
                    action: SpecialInput::Command { .. },
                    ..
                } => !perms.can_eval_commands,
                ClientMsg::SpecialAction {
                    action: SpecialInput::Key { .. },
                    ..
                } => !perms.can_edit,
                ClientMsg::SaveBuffer { .. } | ClientMsg::SaveBufferAs { .. } => !perms.can_save,
                ClientMsg::OpenFile { .. }
                | ClientMsg::OpenMagit { .. }
                | ClientMsg::SearchProject { .. }
                | ClientMsg::CompletePath { .. }
                | ClientMsg::ListDirectory { .. } => !perms.can_open_files,
                ClientMsg::EvalCommand { .. } => !perms.can_eval_commands,
                _ => false,
            };
            if denied {
                let op_id = match &other {
                    ClientMsg::TextEdit { client_op_id, .. }
                    | ClientMsg::GridOp { client_op_id, .. }
                    | ClientMsg::HexEdit { client_op_id, .. } => Some(*client_op_id),
                    _ => None,
                };
                let _ = outbox.try_push(ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "permission denied for this access level".into(),
                    client_op_id: op_id,
                });
                return;
            }
            // Enforce payload & batch caps on text edits.
            if let ClientMsg::TextEdit {
                edits,
                client_op_id,
                ..
            } = &other
            {
                if edits.len() > MAX_EDITS_PER_BATCH {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: format!("edit batch exceeds {MAX_EDITS_PER_BATCH} edits"),
                        client_op_id: Some(*client_op_id),
                    });
                    return;
                }
                let total: usize = edits.iter().map(|e| e.text.len()).sum();
                if total > MAX_EDIT_BYTES {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: "edit exceeds 16 MiB cap".into(),
                        client_op_id: Some(*client_op_id),
                    });
                    return;
                }
            }
            for r in backend.handle_client_msg(client_id, perms, other) {
                let _ = outbox.try_push(r);
            }
        }
    }
}
