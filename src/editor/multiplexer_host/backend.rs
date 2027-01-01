//! [`MultiplexerBackend`] bridge forwarding server worker threads onto GPUI's foreground [`Editor`].

use super::*;

pub(super) struct EditorMultiplexerBackend {
    pub(super) sync: Arc<Mutex<HostSyncStore>>,
    pub(super) tx: futures::channel::mpsc::UnboundedSender<MultiplexerHostRequest>,
}

impl EditorMultiplexerBackend {
    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> MultiplexerHostRequest) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.tx.unbounded_send(make(tx)).ok()?;
        rx.recv_timeout(HOST_ASK_TIMEOUT).ok()
    }
}

impl MultiplexerBackend for EditorMultiplexerBackend {
    fn session_id(&self) -> String {
        self.sync.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.sync.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.sync.lock().unwrap().cwd.clone()
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec![
            "text".into(),
            "special".into(),
            "terminal".into(),
            "term_paste".into(),
            "term_rich".into(),
            "term_scrollback".into(),
            "spawn_terminal".into(),
            "magit".into(),
            "uploads".into(),
            "prose_images".into(),
            "grid".into(),
            "hex".into(),
            "lsp".into(),
            "prompts".into(),
            "transients".into(),
            "tab_groups".into(),
            "close_tab_group".into(),
            "syntax_highlights".into(),
            "theme".into(),
            "term_notifications".into(),
            "redo".into(),
            "commands".into(),
            "directory".into(),
            "suspend_resume".into(),
            "batch_subscribe".into(),
            "deflate".into(),
        ];
        caps.dedup();
        caps
    }

    fn theme_palette(&self) -> Option<WireThemePalette> {
        self.ask(MultiplexerHostRequest::GetThemePalette)
    }

    fn list_buffers(&self) -> Vec<BufferSummary> {
        self.ask(MultiplexerHostRequest::ListBuffers)
            .unwrap_or_default()
    }

    fn list_tab_groups(&self) -> Vec<WireTabGroup> {
        self.ask(MultiplexerHostRequest::ListTabGroups)
            .unwrap_or_default()
    }

    fn list_buffers_and_tab_groups(&self) -> (Vec<BufferSummary>, Vec<WireTabGroup>) {
        self.ask(MultiplexerHostRequest::ListBuffersAndTabGroups)
            .unwrap_or_default()
    }

    fn subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        self.ask(|reply| MultiplexerHostRequest::Subscribe {
            client_id,
            buf_id,
            last_seen_rev,
            viewport,
            reply,
        })
        .unwrap_or_else(|| Err((ErrorCode::Internal, "editor did not respond".into())))
    }

    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        self.ask(|reply| MultiplexerHostRequest::ReadBufferBytes {
            buf_id,
            offset,
            len,
            reply,
        })
        .unwrap_or_else(|| Err((ErrorCode::Internal, "editor did not respond".into())))
    }

    fn read_blob(&self, sha256: &str) -> Option<Vec<u8>> {
        self.sync.lock().unwrap().blobs.get(sha256).cloned()
    }

    fn upload_buffer_image(
        &self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        self.ask(|reply| MultiplexerHostRequest::UploadBufferImage {
            buf_id,
            filename: filename.to_string(),
            bytes: bytes.to_vec(),
            reply,
        })
        .unwrap_or_else(|| Err((ErrorCode::Internal, "editor did not respond".into())))
    }

    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        // Offload filesystem search & path completion directly onto the server
        // worker thread so large directory walks never freeze GPUI's UI thread!
        match msg {
            ClientMsg::CompletePath { req_id, prefix } => {
                let exclude = self.sync.lock().unwrap().exclude_patterns.clone();
                let entries = file_completions(&prefix)
                    .into_iter()
                    .filter(|entry| {
                        let p = Path::new(entry);
                        let base = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| entry.clone());
                        if is_excluded_buffer(&base, Some(entry), &exclude) {
                            return false;
                        }
                        if let Ok(canon) = std::fs::canonicalize(p) {
                            let cstr = canon.to_string_lossy();
                            let cbase = canon
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| cstr.to_string());
                            if is_excluded_buffer(&cbase, Some(&cstr), &exclude) {
                                return false;
                            }
                        }
                        true
                    })
                    .collect();
                vec![ServerMsg::PathCompletions { req_id, entries }]
            }
            ClientMsg::ListDirectory { req_id, path } => {
                let (cwd, exclude) = {
                    let sync = self.sync.lock().unwrap();
                    (sync.cwd.clone(), sync.exclude_patterns.clone())
                };
                let dir_path = path
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(cwd));
                match crate::multiplexer::list_directory_entries(&dir_path, &exclude) {
                    Ok((resolved_path, entries)) => vec![ServerMsg::DirectoryListing {
                        req_id,
                        path: resolved_path,
                        entries,
                    }],
                    Err(message) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::SearchProject {
                req_id,
                query,
                root,
            } => {
                let (cwd, exclude) = {
                    let sync = self.sync.lock().unwrap();
                    (sync.cwd.clone(), sync.exclude_patterns.clone())
                };
                let dir = root.unwrap_or(cwd);
                let matches = search_project_files(&dir, &query, 100, &exclude);
                vec![ServerMsg::SearchResults { req_id, matches }]
            }
            other => self
                .ask(|reply| MultiplexerHostRequest::ClientMsg {
                    client_id,
                    perms: perms.clone(),
                    msg: other,
                    reply,
                })
                .unwrap_or_else(|| {
                    vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: "editor did not respond".into(),
                        client_op_id: None,
                    }]
                }),
        }
    }

    fn handle_term_input(
        &self,
        client_id: ClientId,
        _perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    ) {
        let _ = self.tx.unbounded_send(MultiplexerHostRequest::TermInput {
            client_id,
            buf_id,
            bytes: bytes.to_vec(),
        });
    }

    fn on_client_unsubscribed(&self, client_id: ClientId, buf_id: BufferId) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::ClientUnsubscribed { client_id, buf_id });
    }

    fn on_client_suspended(&self, client_id: ClientId) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::ClientSuspended(client_id));
    }

    fn on_client_disconnected(&self, client_id: ClientId) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::ClientDisconnected(client_id));
    }

    fn on_status_changed(&self) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::StatusChanged);
    }

    fn log(&self, line: String) {
        let _ = self.tx.unbounded_send(MultiplexerHostRequest::Log(line));
    }
}

/// Foreground drain loop forwarding [`MultiplexerHostRequest`]s onto [`Editor`].
pub(super) async fn drain_multiplexer_host(
    mut rx: futures::channel::mpsc::UnboundedReceiver<MultiplexerHostRequest>,
    editor: WeakEntity<Editor>,
    cx: &mut AsyncApp,
) {
    while let Some(req) = rx.next().await {
        let ok = editor
            .update(cx, |ed, cx| ed.handle_multiplexer_host_request(req, cx))
            .is_ok();
        if !ok {
            break;
        }
    }
}
