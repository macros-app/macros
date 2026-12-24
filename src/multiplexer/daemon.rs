//! Phase 6 — Headless Daemon Mode (`macros --serve`).
//!
//! Runs a UI-free [`SessionCore`] backed by [`MultiplexerServer`] without initializing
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
use crate::multiplexer::config::{AuthPolicyKind, TransportMode, load_config};
use crate::multiplexer::ot::{RevisionLog, apply_edits_to_buffer};
use crate::multiplexer::protocol::{
    BufferSummary, ClientMsg, DecorationState, ErrorCode, ServerMsg, TextMeta, ViewportHint,
};
use crate::multiplexer::server::{
    MultiplexerBackend, MultiplexerHub, MultiplexerServer, new_session_id,
};
use crate::multiplexer::transport::local_https::LocalHttpsTransport;
use crate::multiplexer::transport::tailnet::{TailnetConfig, TailnetTransport};
use crate::multiplexer::transport::{AuthPolicy, MultiplexerTransport, TransportStatus};
use crate::multiplexer::{
    AccessLevel, BufferId, BufferKind, ClientId, DEFAULT_EXCLUDE_PATTERNS, MAX_EDIT_BYTES,
    PeerPermissions, is_excluded_buffer, multiplexer_state_dir, random_hex,
};

static DAEMON_STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_daemon_signal(_sig: libc::c_int) {
    DAEMON_STOP.store(true, Ordering::SeqCst);
}

fn install_daemon_signal_handlers() {
    DAEMON_STOP.store(false, Ordering::SeqCst);
    #[cfg(unix)]
    // SAFETY: `on_daemon_signal` only calls an async-signal-safe atomic store.
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_daemon_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_daemon_signal as *const () as libc::sighandler_t,
        );
    }
}

/// Maximum file size the headless daemon will load into memory (64 MiB).
const MAX_DAEMON_FILE_BYTES: u64 = 64 << 20;

/// Resolve a path relative to `cwd` and canonicalize either the file itself or
/// its existing parent directory so symlinked/relative paths (`..`) cannot
/// bypass sensitive exclusion patterns.
fn resolve_canonical_path(cwd: &str, path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        PathBuf::from(cwd).join(path)
    };
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    abs
}

/// Read a regular file with a 64 MiB cap (rejects directories, FIFOs, devices).
fn read_daemon_file_checked(abs: &Path) -> Result<Vec<u8>, String> {
    if !abs.exists() {
        return Ok(Vec::new());
    }
    let meta = std::fs::metadata(abs).map_err(|e| format!("stat {}: {e}", abs.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "refusing to open non-regular file {}",
            abs.display()
        ));
    }
    if meta.len() > MAX_DAEMON_FILE_BYTES {
        return Err(format!(
            "file {} exceeds {} MiB limit",
            abs.display(),
            MAX_DAEMON_FILE_BYTES >> 20
        ));
    }
    std::fs::read(abs).map_err(|e| format!("read {}: {e}", abs.display()))
}

/// Atomically save a user file via temp file + rename in the same directory.
fn write_file_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let suffix = random_hex(6).unwrap_or_else(|_| format!("{}", std::process::id()));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("macros-save");
    let tmp = path.with_file_name(format!(".{file_name}.{suffix}.tmp"));
    let existing_perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("create temp for {}: {e}", path.display()))?;
    if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", path.display()));
    }
    drop(f);
    if let Some(perms) = existing_perms {
        let _ = std::fs::set_permissions(&tmp, perms);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename {}: {e}", path.display()));
    }
    Ok(())
}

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
        let abs = resolve_canonical_path(&self.cwd, path);
        if let Some(existing) = self.docs.values().find(|d| d.path.as_deref() == Some(&abs)) {
            return Ok(existing.id);
        }
        let bytes = read_daemon_file_checked(&abs)?;
        Ok(self.insert_loaded_file(abs, bytes))
    }

    pub fn insert_loaded_file(&mut self, abs: PathBuf, bytes: Vec<u8>) -> BufferId {
        if let Some(existing) = self.docs.values().find(|d| d.path.as_deref() == Some(&abs)) {
            return existing.id;
        }
        let name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.to_string_lossy().to_string());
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
            id
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let mode = guess_mode(&abs);
            self.add_text_buffer(name, Some(abs), text, mode)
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

/// [`MultiplexerBackend`] backed directly by a thread-safe headless [`SessionCore`].
pub struct HeadlessMultiplexerBackend {
    pub core: Arc<Mutex<SessionCore>>,
    pub hub: Arc<MultiplexerHub>,
}

impl MultiplexerBackend for HeadlessMultiplexerBackend {
    fn session_id(&self) -> String {
        self.core.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.core.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.core.lock().unwrap().cwd.clone()
    }

    fn capabilities(&self) -> Vec<String> {
        vec!["text".into(), "hex".into(), "deflate".into()]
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
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a text buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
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
                let (applied, inverse) = apply_edits_to_buffer(&mut doc.buffer, &rebased);
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, applied.clone(), inverse);
                drop(core);

                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::TextDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        edits: applied.clone(),
                    },
                );
                vec![ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    edits: applied,
                }]
            }
            ClientMsg::TextUndo { buf_id, redo } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                if redo {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "remote redo is not supported yet".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text || doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer cannot be undone".into(),
                        client_op_id: None,
                    }];
                }
                let Some(undo_edits) = doc.rev_log.prepare_selective_undo(client_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "no recent edit to undo".into(),
                        client_op_id: None,
                    }];
                };
                let (applied, inverse) = apply_edits_to_buffer(&mut doc.buffer, &undo_edits);
                doc.modified = true;
                let rev = doc.rev_log.push_undo(client_id, applied.clone(), inverse);
                drop(core);

                let delta = ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: None,
                    edits: applied,
                };
                self.hub
                    .broadcast_to_subscribers_except(buf_id, Some(client_id), delta.clone());
                vec![delta]
            }
            ClientMsg::UpdateViewport { buf_id, viewport } => {
                let core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get(&buf_id).filter(|d| core.is_allowed(d)) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if let (
                    BufferKind::Hex,
                    ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    },
                ) = (doc.kind, viewport)
                {
                    let bytes = doc.hex_bytes.as_deref().unwrap_or(&[]);
                    let start = byte_offset.min(bytes.len());
                    let end = (start + byte_len.min(256 * 1024)).min(bytes.len());
                    return vec![ServerMsg::HexSnapshot {
                        buf_id,
                        rev: doc.rev_log.current_rev(),
                        byte_len: bytes.len(),
                        page_offset: start,
                        bytes_b64: B64.encode(&bytes[start..end]),
                    }];
                }
                vec![]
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
                let decoded = match op.decode_checked(MAX_EDIT_BYTES) {
                    Ok(d) => d,
                    Err((code, message)) => {
                        return vec![ServerMsg::Error {
                            code,
                            message,
                            client_op_id: Some(client_op_id),
                        }];
                    }
                };
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a text buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(bytes) = doc.hex_bytes.as_mut() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a hex buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                decoded.apply_to_vec(bytes);
                let new_len = bytes.len();
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, vec![], vec![]);
                drop(core);

                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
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
                let (cwd, exclude_patterns) = {
                    let core = self.core.lock().unwrap();
                    (core.cwd.clone(), core.exclude_patterns.clone())
                };
                let abs = resolve_canonical_path(&cwd, Path::new(&path));
                let abs_str = abs.to_string_lossy();
                let basename = abs
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| abs_str.to_string());
                if is_excluded_buffer(&basename, Some(&abs_str), &exclude_patterns)
                    || is_excluded_buffer(&basename, Some(&path), &exclude_patterns)
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: format!("path '{path}' matches sensitive exclusion pattern"),
                        client_op_id: None,
                    }];
                }
                // Check if already open before doing disk I/O.
                if let Some(existing) = self
                    .core
                    .lock()
                    .unwrap()
                    .docs
                    .values()
                    .find(|d| d.path.as_deref() == Some(abs.as_path()))
                    .map(SessionCore::summary_of)
                {
                    return vec![ServerMsg::BufferAdded { summary: existing }];
                }
                let bytes = match read_daemon_file_checked(&abs) {
                    Ok(b) => b,
                    Err(e) => {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: e,
                            client_op_id: None,
                        }];
                    }
                };
                let mut core = self.core.lock().unwrap();
                let id = core.insert_loaded_file(abs, bytes);
                let summary = SessionCore::summary_of(&core.docs[&id]);
                drop(core);
                self.hub.broadcast_all(ServerMsg::BufferAdded { summary });
                vec![]
            }
            ClientMsg::SaveBuffer { buf_id } => {
                if !perms.can_save {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let (path, data, saved_rev) = {
                    let core = self.core.lock().unwrap();
                    let Some(doc) = core.docs.get(&buf_id).filter(|d| core.is_allowed(d)) else {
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
                    (path, data, doc.rev_log.current_rev())
                };
                if let Err(e) = write_file_atomic(&path, &data) {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: format!("save {}: {e}", path.display()),
                        client_op_id: None,
                    }];
                }
                let summary = {
                    let mut core = self.core.lock().unwrap();
                    let Some(doc) = core.docs.get_mut(&buf_id) else {
                        return vec![];
                    };
                    if doc.rev_log.current_rev() == saved_rev {
                        doc.modified = false;
                    }
                    SessionCore::summary_of(doc)
                };
                self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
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
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                if core.docs.remove(&buf_id).is_some() {
                    drop(core);
                    self.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
                }
                vec![]
            }
            _ => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "operation not supported by headless multiplexer daemon".into(),
                client_op_id: None,
            }],
        }
    }

    fn handle_term_input(&self, _c: ClientId, _p: &PeerPermissions, _b: BufferId, _bytes: &[u8]) {}

    fn on_client_disconnected(&self, _client_id: ClientId) {}

    fn log(&self, line: String) {
        eprintln!("[macros-multiplexer] {line}");
    }
}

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
    let mut files: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tailscale" => transport_mode = TransportMode::Tailnet,
            "--local-https" => transport_mode = TransportMode::LocalHttps,
            "--ephemeral" | "--multiplexer-ephemeral" => ephemeral = true,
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
    if !cfg.exclude_patterns.is_empty() {
        core.exclude_patterns = cfg.exclude_patterns.clone();
    }
    for f in &files {
        if let Err(e) = core.open_file(f) {
            eprintln!("macros --serve: warning: {e}");
        }
    }

    let shared_names: Vec<String> = {
        let mut names: Vec<String> = core
            .docs
            .values()
            .filter(|d| core.is_allowed(d))
            .map(|d| d.name.clone())
            .collect();
        names.sort();
        names
    };
    let hub = Arc::new(MultiplexerHub::new());
    let backend: Arc<dyn MultiplexerBackend> = Arc::new(HeadlessMultiplexerBackend {
        core: Arc::new(Mutex::new(core)),
        hub: hub.clone(),
    });

    let auth_handle: Arc<Mutex<AuthPolicy>>;
    let pairing_slot: Arc<Mutex<Option<Arc<crate::multiplexer::server::PairingStore>>>> =
        Arc::new(Mutex::new(None));
    let transport: Arc<dyn MultiplexerTransport> = match transport_mode {
        TransportMode::LocalHttps => {
            let tok = match token.or_else(|| random_hex(24).ok()) {
                Some(t) => t,
                None => {
                    eprintln!("macros --serve: OS CSPRNG failed while generating bearer token");
                    return 1;
                }
            };
            let tr = match LocalHttpsTransport::bind(bind_addr, port, None) {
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

    let server =
        MultiplexerServer::start_with_auth_handle(transport.clone(), auth_handle, backend, hub);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::client::{fetch_buffer_list, pair_exchange};
    use crate::multiplexer::config::parse_pair_uri;

    #[test]
    fn headless_daemon_serves_text_and_hex_without_gui() {
        let tmp = std::env::temp_dir().join(format!(
            "macros-daemon-test-{}",
            crate::multiplexer::random_hex(6).unwrap()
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
        let hub = Arc::new(MultiplexerHub::new());
        let backend: Arc<dyn MultiplexerBackend> = Arc::new(HeadlessMultiplexerBackend {
            core: Arc::new(Mutex::new(core)),
            hub: hub.clone(),
        });
        let server = MultiplexerServer::start(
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
