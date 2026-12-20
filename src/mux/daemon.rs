//! Phase 6 — Headless Daemon Mode (`macros --serve`).
//!
//! Runs a UI-free [`SessionCore`] backed by [`MuxServer`] without initializing
//! GPUI or opening any OS window — works on headless Linux/macOS/Windows
//! servers, containers, and SSH boxes!
//!
//! Supports both `--tailscale` (pure-Rust Tailscale device node with browser
//! login or `--auth-key`, automatic `*.ts.net` HTTPS cert, `owner-only` ACL)
//! and `--local-https` (self-signed TLS + SHA-256 fingerprint + pairing URI).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::buffer::Buffer;
use crate::mux::config::{AuthPolicyKind, TransportMode, load_config};
use crate::mux::ot::{RevisionLog, clamp_char_boundary};
use crate::mux::protocol::{
    BufferSummary, ByteEdit, ClientMsg, DecorationState, ErrorCode, HexMutation, ServerMsg,
    TextMeta, ViewportHint,
};
use crate::mux::server::{MuxBackend, MuxHub, MuxServer, new_session_id};
use crate::mux::transport::local_https::LocalHttpsTransport;
use crate::mux::transport::tailnet::{TailnetConfig, TailnetTransport};
use crate::mux::transport::{AuthPolicy, MuxTransport, TransportStatus};
use crate::mux::{
    AccessLevel, BufferId, BufferKind, ClientId, DEFAULT_EXCLUDE_PATTERNS, PeerPermissions,
    is_excluded_buffer, mux_state_dir, random_hex,
};

/// One headless buffer managed by [`SessionCore`].
pub struct HeadlessDoc {
    pub id: BufferId,
    pub name: String,
    pub path: Option<PathBuf>,
    pub kind: BufferKind,
    pub buffer: Buffer,
    pub hex_bytes: Option<Vec<u8>>,
    pub major_mode: String,
    pub modified: bool,
    pub read_only: bool,
    pub rev_log: RevisionLog,
}

/// UI-free session container holding open buffers, OT revision logs, and file I/O.
pub struct SessionCore {
    pub session_id: String,
    pub host_name: String,
    pub cwd: String,
    pub exclude_patterns: Vec<String>,
    pub docs: HashMap<BufferId, HeadlessDoc>,
    next_id: BufferId,
}

impl SessionCore {
    pub fn new(host_name: String, cwd: String) -> Self {
        let mut core = Self {
            session_id: new_session_id(),
            host_name,
            cwd,
            exclude_patterns: DEFAULT_EXCLUDE_PATTERNS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            docs: HashMap::new(),
            next_id: 1,
        };
        core.add_text_buffer("*scratch*".into(), None, String::new(), "fundamental");
        core
    }

    pub fn add_text_buffer(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        contents: String,
        major_mode: &str,
    ) -> BufferId {
        let id = self.next_id;
        self.next_id += 1;
        self.docs.insert(
            id,
            HeadlessDoc {
                id,
                name,
                path,
                kind: BufferKind::Text,
                buffer: Buffer::new(&contents),
                hex_bytes: None,
                major_mode: major_mode.to_string(),
                modified: false,
                read_only: false,
                rev_log: RevisionLog::new(0),
            },
        );
        id
    }

    pub fn open_file(&mut self, path: &Path) -> Result<BufferId, String> {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            PathBuf::from(&self.cwd).join(path)
        };
        if let Some(existing) = self.docs.values().find(|d| d.path.as_deref() == Some(&abs)) {
            return Ok(existing.id);
        }
        let name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.to_string_lossy().to_string());
        let bytes = if abs.exists() {
            std::fs::read(&abs).map_err(|e| format!("read {}: {e}", abs.display()))?
        } else {
            Vec::new()
        };
        let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
        if is_binary {
            let id = self.next_id;
            self.next_id += 1;
            self.docs.insert(
                id,
                HeadlessDoc {
                    id,
                    name,
                    path: Some(abs),
                    kind: BufferKind::Hex,
                    buffer: Buffer::new(""),
                    hex_bytes: Some(bytes),
                    major_mode: "hex-mode".into(),
                    modified: false,
                    read_only: false,
                    rev_log: RevisionLog::new(0),
                },
            );
            Ok(id)
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let mode = guess_mode(&abs);
            Ok(self.add_text_buffer(name, Some(abs), text, mode))
        }
    }

    fn is_allowed(&self, doc: &HeadlessDoc) -> bool {
        let path_str = doc.path.as_ref().map(|p| p.to_string_lossy());
        !is_excluded_buffer(&doc.name, path_str.as_deref(), &self.exclude_patterns)
    }

    fn summary_of(doc: &HeadlessDoc) -> BufferSummary {
        let size_hint = doc
            .hex_bytes
            .as_ref()
            .map_or_else(|| doc.buffer.len(), Vec::len);
        BufferSummary {
            buf_id: doc.id,
            name: doc.name.clone(),
            kind: doc.kind,
            path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            major_mode: doc.major_mode.clone(),
            modified: doc.modified,
            read_only: doc.read_only,
            rev: doc.rev_log.current_rev(),
            special_mode: None,
            size_hint,
        }
    }
}

fn guess_mode(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "rs" => "rust-mode",
        "scm" => "scheme-mode",
        "py" => "python-mode",
        "js" | "mjs" | "cjs" => "javascript-mode",
        "ts" | "tsx" => "typescript-mode",
        "go" => "go-mode",
        "md" => "markdown-mode",
        "json" => "json-mode",
        "toml" => "toml-mode",
        "yaml" | "yml" => "yaml-mode",
        _ => "fundamental",
    }
}

/// [`MuxBackend`] backed directly by a thread-safe headless [`SessionCore`].
pub struct HeadlessMuxBackend {
    pub core: Arc<Mutex<SessionCore>>,
    pub hub: Arc<MuxHub>,
}

impl MuxBackend for HeadlessMuxBackend {
    fn session_id(&self) -> String {
        self.core.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.core.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.core.lock().unwrap().cwd.clone()
    }

    fn list_buffers(&self) -> Vec<BufferSummary> {
        let core = self.core.lock().unwrap();
        let mut out: Vec<BufferSummary> = core
            .docs
            .values()
            .filter(|d| core.is_allowed(d))
            .map(SessionCore::summary_of)
            .collect();
        out.sort_by_key(|b| b.buf_id);
        out
    }

    fn subscribe(
        &self,
        _client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        let core = self.core.lock().unwrap();
        let doc = core.docs.get(&buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !core.is_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(since) = last_seen_rev
            && doc.kind == BufferKind::Text
            && let Some(catchup) = doc.rev_log.deltas_since(since)
        {
            return Ok(catchup
                .into_iter()
                .map(|op| ServerMsg::TextDelta {
                    buf_id,
                    rev: op.rev,
                    origin_client: op.origin_client,
                    ack_client_op: None,
                    edits: op.edits.clone(),
                })
                .collect());
        }
        match doc.kind {
            BufferKind::Hex => {
                let bytes = doc.hex_bytes.as_deref().unwrap_or(&[]);
                let (offset, len) = match viewport {
                    Some(ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    }) => (byte_offset.min(bytes.len()), byte_len.min(256 * 1024)),
                    _ => (0, 64 * 1024),
                };
                let end = (offset + len).min(bytes.len());
                Ok(vec![ServerMsg::HexSnapshot {
                    buf_id,
                    rev: doc.rev_log.current_rev(),
                    byte_len: bytes.len(),
                    page_offset: offset,
                    bytes_b64: B64.encode(&bytes[offset..end]),
                }])
            }
            _ => Ok(vec![ServerMsg::TextSnapshot {
                buf_id,
                rev: doc.rev_log.current_rev(),
                text: doc.buffer.full_text(),
                meta: Box::new(TextMeta {
                    name: doc.name.clone(),
                    path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    major_mode: doc.major_mode.clone(),
                    minor_modes: vec![],
                    modified: doc.modified,
                    read_only: doc.read_only,
                    special_mode: None,
                    narrow: None,
                    locals: HashMap::new(),
                }),
                decorations: Box::new(DecorationState::default()),
            }]),
        }
    }

    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        let core = self.core.lock().unwrap();
        let doc = core.docs.get(&buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !core.is_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(bytes) = &doc.hex_bytes {
            let start = offset.min(bytes.len());
            let end = (start + len.min(1024 * 1024)).min(bytes.len());
            Ok((bytes[start..end].to_vec(), bytes.len()))
        } else {
            let text = doc.buffer.full_text();
            let raw = text.as_bytes();
            let start = offset.min(raw.len());
            let end = (start + len.min(1024 * 1024)).min(raw.len());
            Ok((raw[start..end].to_vec(), raw.len()))
        }
    }

    fn read_blob(&self, _sha256: &str) -> Option<Vec<u8>> {
        None
    }

    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        match msg {
            ClientMsg::TextEdit {
                buf_id,
                base_rev,
                client_op_id,
                edits,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get_mut(&buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                };
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(rebased) = doc.rev_log.rebase_edits(base_rev, &edits, client_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ResyncRequired,
                        message: "revision outside history window".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let mut inverse = Vec::with_capacity(rebased.len());
                for e in &rebased {
                    let snap = doc.buffer.full_text();
                    let s = clamp_char_boundary(&snap, e.start.min(snap.len()));
                    let en = clamp_char_boundary(&snap, e.end.min(snap.len())).max(s);
                    let removed = snap[s..en].to_string();
                    doc.buffer.replace(s..en, &e.text);
                    inverse.push(ByteEdit::new(s, s + e.text.len(), removed));
                }
                inverse.reverse();
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, rebased.clone(), inverse);
                drop(core);

                let delta = ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    edits: rebased.clone(),
                };
                self.hub.broadcast_to_subscribers(
                    buf_id,
                    ServerMsg::TextDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        edits: rebased,
                    },
                );
                vec![delta]
            }
            ClientMsg::HexEdit {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get_mut(&buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let Some(bytes) = doc.hex_bytes.as_mut() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a hex buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                match &op {
                    HexMutation::Overwrite { offset, bytes_b64 } => {
                        let data = B64.decode(bytes_b64).unwrap_or_default();
                        let s = (*offset).min(bytes.len());
                        let e = (s + data.len()).min(bytes.len());
                        bytes.splice(s..e, data);
                    }
                    HexMutation::Insert { offset, bytes_b64 } => {
                        let data = B64.decode(bytes_b64).unwrap_or_default();
                        let s = (*offset).min(bytes.len());
                        bytes.splice(s..s, data);
                    }
                    HexMutation::Delete { offset, len } => {
                        let s = (*offset).min(bytes.len());
                        let e = (s + *len).min(bytes.len());
                        bytes.drain(s..e);
                    }
                }
                let new_len = bytes.len();
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, vec![], vec![]);
                drop(core);

                self.hub.broadcast_to_subscribers(
                    buf_id,
                    ServerMsg::HexDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        op: op.clone(),
                        new_len,
                    },
                );
                vec![ServerMsg::HexDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    op,
                    new_len,
                }]
            }
            ClientMsg::OpenFile { path } => {
                if !perms.can_open_files {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "cannot open files".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                match core.open_file(Path::new(&path)) {
                    Ok(id) => {
                        let summary = SessionCore::summary_of(&core.docs[&id]);
                        drop(core);
                        self.hub.broadcast_all(ServerMsg::BufferAdded { summary });
                        vec![]
                    }
                    Err(e) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: e,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::SaveBuffer { buf_id } => {
                if !perms.can_save {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get_mut(&buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let Some(path) = doc.path.clone() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer has no visited file path".into(),
                        client_op_id: None,
                    }];
                };
                let data = doc
                    .hex_bytes
                    .clone()
                    .unwrap_or_else(|| doc.buffer.full_text().into_bytes());
                if let Err(e) = std::fs::write(&path, data) {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: format!("save {}: {e}", path.display()),
                        client_op_id: None,
                    }];
                }
                doc.modified = false;
                vec![]
            }
            ClientMsg::KillBuffer { buf_id } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                if core.docs.remove(&buf_id).is_some() {
                    drop(core);
                    self.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
                }
                vec![]
            }
            _ => vec![],
        }
    }

    fn handle_term_input(&self, _c: ClientId, _p: &PeerPermissions, _b: BufferId, _bytes: &[u8]) {}

    fn on_client_disconnected(&self, _client_id: ClientId) {}

    fn log(&self, line: String) {
        eprintln!("[macros-mux] {line}");
    }
}

/// CLI entry point for `macros --serve [OPTIONS] [FILE...]`.
pub fn run_serve(args: &[String]) -> i32 {
    let state_dir = mux_state_dir();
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
    let mut files: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tailscale" => transport_mode = TransportMode::Tailnet,
            "--local-https" => transport_mode = TransportMode::LocalHttps,
            "--ephemeral" | "--mux-ephemeral" => ephemeral = true,
            "--name" | "--mux-name" => {
                if let Some(v) = args.get(i + 1) {
                    hostname = v.clone();
                    i += 2;
                    continue;
                }
            }
            "--port" => {
                if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u16>().ok()) {
                    port = v;
                    i += 2;
                    continue;
                }
            }
            "--bind" => {
                if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<IpAddr>().ok()) {
                    bind_addr = v;
                    i += 2;
                    continue;
                }
            }
            "--auth-key" => {
                if let Some(v) = args.get(i + 1) {
                    auth_key = Some(v.clone());
                    i += 2;
                    continue;
                }
            }
            "--token" => {
                if let Some(v) = args.get(i + 1) {
                    token = Some(v.clone());
                    i += 2;
                    continue;
                }
            }
            "-h" | "--help" => {
                println!(
                    "Usage: macros --serve [--tailscale | --local-https] [--name <hostname>] \
                     [--port <port>] [--bind <ip>] [--auth-key <tskey>] [--token <token>] \
                     [--ephemeral] [FILE...]"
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
    for f in &files {
        if let Err(e) = core.open_file(f) {
            eprintln!("macros --serve: warning: {e}");
        }
    }

    let hub = Arc::new(MuxHub::new());
    let backend: Arc<dyn MuxBackend> = Arc::new(HeadlessMuxBackend {
        core: Arc::new(Mutex::new(core)),
        hub: hub.clone(),
    });

    let (transport, auth_policy): (Arc<dyn MuxTransport>, AuthPolicy) = match transport_mode {
        TransportMode::LocalHttps => {
            let tok = token
                .or_else(|| random_hex(24).ok())
                .unwrap_or_else(|| "macros-headless-token".into());
            let tr = match LocalHttpsTransport::bind(bind_addr, port, None) {
                Ok(t) => Arc::new(t),
                Err(e) => {
                    eprintln!("macros --serve: bind failed: {e}");
                    return 1;
                }
            };
            (
                tr,
                AuthPolicy::Token {
                    token: tok,
                    level: AccessLevel::Owner,
                },
            )
        }
        TransportMode::Tailnet => {
            let policy = match cfg.auth_policy {
                AuthPolicyKind::Token => AuthPolicy::Token {
                    token: token
                        .or_else(|| random_hex(24).ok())
                        .unwrap_or_else(|| "macros-headless-token".into()),
                    level: AccessLevel::Owner,
                },
                _ => AuthPolicy::OwnerOnly {
                    owner_user_id: None,
                    owner_login: None,
                    host_is_tagged: false,
                    bearer_token: token,
                },
            };
            let ts = Arc::new(TailnetTransport::start(TailnetConfig {
                hostname: hostname.clone(),
                control_url: cfg.control_url.clone(),
                auth_key,
                ephemeral,
                state_dir,
                open_browser_on_auth: false,
                on_status: Some(Arc::new(|st| match st {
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
                    TransportStatus::Online { base_url, .. } => {
                        println!("Macros headless mux server online at {base_url}");
                    }
                    TransportStatus::Error { message } => {
                        eprintln!("macros --serve: Tailscale error: {message}");
                    }
                    _ => {}
                })),
                ..Default::default()
            }));
            (ts, policy)
        }
    };

    let server = MuxServer::start(transport.clone(), auth_policy, backend, hub);
    if let Ok(pairing) = server.create_pairing(AccessLevel::Owner) {
        println!("Endpoint:    https://{}", server.authority());
        println!("Pairing URI: {}", pairing.uri);
        println!("Pair Code:   {} (valid 5 min, single-use)", pairing.code);
    }

    // Block until Ctrl-C / termination signal.
    let stop = Arc::new(AtomicBool::new(false));
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(250));
    }
    server.stop("daemon shutting down");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::client::{fetch_buffer_list, pair_exchange};
    use crate::mux::config::parse_pair_uri;

    #[test]
    fn headless_daemon_serves_text_and_hex_without_gui() {
        let tmp = std::env::temp_dir().join(format!(
            "macros-daemon-test-{}",
            crate::mux::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("hello.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let bin_file = tmp.join("blob.bin");
        std::fs::write(&bin_file, [0x00u8, 0xDE, 0xAD, 0xBE, 0xEF]).unwrap();

        let mut core = SessionCore::new("headless-box".into(), tmp.to_string_lossy().into());
        let txt_id = core.open_file(&file).unwrap();
        let hex_id = core.open_file(&bin_file).unwrap();
        assert_eq!(core.docs[&txt_id].kind, BufferKind::Text);
        assert_eq!(core.docs[&hex_id].kind, BufferKind::Hex);

        let tr =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let hub = Arc::new(MuxHub::new());
        let backend: Arc<dyn MuxBackend> = Arc::new(HeadlessMuxBackend {
            core: Arc::new(Mutex::new(core)),
            hub: hub.clone(),
        });
        let server = MuxServer::start(
            tr,
            AuthPolicy::Token {
                token: "daemon-secret".into(),
                level: AccessLevel::Owner,
            },
            backend,
            hub,
        );

        let pairing = server.create_pairing(AccessLevel::Owner).unwrap();
        let parsed = parse_pair_uri(&pairing.uri).unwrap();
        let exchanged = pair_exchange(&parsed, "cli-test").unwrap();
        assert_eq!(exchanged.token.as_deref(), Some("daemon-secret"));

        let buffers = fetch_buffer_list(
            &exchanged.base_url,
            exchanged.token.as_deref(),
            exchanged.cert_fingerprint.as_deref(),
        )
        .unwrap();
        assert!(
            buffers
                .iter()
                .any(|b| b.name == "hello.rs" && b.kind == BufferKind::Text)
        );
        assert!(
            buffers
                .iter()
                .any(|b| b.name == "blob.bin" && b.kind == BufferKind::Hex)
        );

        server.stop("test complete");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
