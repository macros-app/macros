//! Client-side editor integration for the HTTPS Buffer Multiplexer (`src/multiplexer/`).
//!
//! Manages connections to one or more remote Macros hosts, presents remote
//! buffers using the `host:name` naming convention (e.g. `workstation:main.rs`,
//! `workstation:*magit*`, `workstation:*terminal*`), and drives all 5 buffer
//! kinds (Text, Special, Terminal, Grid, Hex) through Macros's existing GPUI
//! renderers without spawning local PTYs or touching remote filesystems directly.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures::StreamExt;
use gpui::{AsyncApp, Context, Task, WeakEntity};
use unicode_width::UnicodeWidthChar as _;

mod actions;
mod dashboard;
mod dispatch;
mod remote_term;
mod tab_groups;
#[cfg(test)]
mod tests;

use dashboard::attach_remote_language;
pub(crate) use remote_term::RemoteTerminalState;

use super::*;
use crate::multiplexer::client::{
    MultiplexerClientConfig, MultiplexerClientEvent, MultiplexerClientHandle,
    default_alias_for_url, normalize_base_url, pair_exchange,
};
use crate::multiplexer::config::{
    AuthPolicyKind, SavedHost, SavedMultiplexerConfig, TransportMode, load_config, load_hosts,
    parse_pair_uri, upsert_host,
};
use crate::multiplexer::grid_wire::apply_wire_cell_style;
use crate::multiplexer::ot::{transform_batch, transform_pos};
use crate::multiplexer::prose_wire::is_prose_major_mode;
use crate::multiplexer::protocol::{
    BufferSummary, ByteEdit, ClientMsg, CursorState, DecorationState, ErrorCode, GridAppliedDelta,
    GridMeta, GridMutation, GridViewportData, HexMutation, PromptKind, RemotePeerCursor, ServerMsg,
    SessionInfo, SpecialInput, ViewportHint, WireGridCell, WirePaneLayout, WireTabGroup,
    WireTermImagePlacement, WireTermPromptMark, WireTermRow, WireTermSnapshot,
};
use crate::multiplexer::term_wire::{
    rustty_mouse_to_wire, term_target_from_wire_link, u8_to_cursor_shape,
};
use crate::multiplexer::{
    BufferId, BufferKind, MAX_UPLOAD_BYTES, multiplexer_cache_dir, multiplexer_state_dir,
    write_bytes_atomic_private,
};

fn default_client_name() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "macros-client".into())
}

fn wire_cell_to_stored(cell: &WireGridCell) -> (String, bool) {
    if let Some(raw) = cell.raw.as_deref() {
        if raw.starts_with('=') {
            (sheets::formula::engine::store_formula(raw), true)
        } else {
            (raw.to_string(), false)
        }
    } else {
        (cell.display.clone(), false)
    }
}

/// Bit flag distinguishing synthetic remote terminal IDs from local PTY IDs.
pub(crate) const REMOTE_TERM_ID_BIT: u64 = 1u64 << 62;

/// Commands invoked via `M-x` that operate on the local client UI/connection
/// and therefore should NOT be forwarded to the remote multiplexer host.
pub(in crate::editor) fn is_client_local_mx_command(name: &str) -> bool {
    let n = name.trim();
    n.is_empty()
        || n == "multiplexer"
        || n.starts_with("multiplexer-")
        || n.starts_with("text-scale-")
        || n.starts_with("zoom-")
        || n.starts_with("windmove-")
        || n.starts_with("split-window-")
        || n.starts_with("describe-")
        || matches!(
            n,
            "quit"
                | "save-buffers-kill-emacs"
                | "open-settings"
                | "settings"
                | "licenses"
                | "about"
                | "check-for-updates"
                | "toggle-fullscreen"
                | "toggle-theme"
                | "load-theme"
                | "set-theme"
                | "helm-M-x"
                | "helm-execute-command"
                | "execute-extended-command"
                | "keyboard-quit"
                | "switch-to-buffer"
                | "helm-buffers-list"
                | "find-file"
                | "helm-find-files"
                | "ibuffer"
                | "delete-window"
                | "delete-other-windows"
                | "other-window"
                | "new-tab-group"
                | "next-tab-group"
                | "previous-tab-group"
                | "close-tab-group"
                | "recenter"
                | "scroll-up"
                | "scroll-down"
        )
}

/// Keybound Scheme commands (like `C-c b` -> `(compile)`, `M-!` ->
/// `(shell-command)`) that operate on the host's filesystem/processes and
/// should execute on the remote server when viewing a remote buffer.
pub(in crate::editor) fn is_remote_keybound_command(name: &str) -> bool {
    let n = name.trim();
    n.starts_with("test-run-")
        || n.starts_with("dap-")
        || matches!(
            n,
            "compile"
                | "recompile"
                | "kill-compilation"
                | "compile-first-error"
                | "compile-next-error"
                | "compile-previous-error"
                | "project-compile"
                | "shell-command"
                | "async-shell-command"
                | "shell"
                | "eshell"
                | "grep"
                | "rg"
                | "ripgrep"
                | "projectile-grep"
                | "project-grep"
                | "test-run"
                | "test-rerun"
                | "dired"
                | "dired-jump"
                | "dired-sidebar-toggle"
        )
}

/// Canonical remote buffer display name: `host:name` (e.g. `workstation:main.rs`).
pub(crate) fn remote_buffer_name(host_alias: &str, remote_name: &str) -> String {
    format!("{host_alias}:{remote_name}")
}

/// Metadata attached to a [`Document`] that proxies a buffer on a remote host.
#[derive(Debug, Clone)]
pub(crate) struct RemoteDocHandle {
    pub host_alias: String,
    pub remote_buf_id: BufferId,
    pub remote_name: String,
    pub kind: BufferKind,
    pub rev: u64,
    /// Single in-flight unacknowledged edit batch `(client_op_id, edits)` (Jupiter OT).
    pub inflight: Option<(u64, Vec<ByteEdit>)>,
    /// Local edits queued while `inflight` awaits ACK; flushed on next ACK.
    pub pending: Vec<ByteEdit>,
    /// Live remote peers editing/viewing this same buffer.
    pub remote_peers: Vec<RemotePeerCursor>,
    /// True while the underlying host connection is disconnected/reconnecting.
    pub disconnected: bool,
    /// Guard preventing echoed host deltas from re-sending back as local edits.
    pub suppress_send: bool,
    /// Last `(top_line, h_scroll)` sent to the host via `ClientMsg::BufferScroll`.
    pub last_sent_scroll: Option<(f32, Option<f32>)>,
}

/// Active connection to one remote multiplexer host.
pub(crate) struct MultiplexerHostConnection {
    pub conn_id: u64,
    pub alias: String,
    pub url: String,
    pub handle: MultiplexerClientHandle,
    pub client_id: u64,
    pub last_session_id: Option<String>,
    pub session: Option<SessionInfo>,
    pub remote_buffers: Vec<BufferSummary>,
    pub remote_tab_groups: Vec<WireTabGroup>,
    pub last_active_remote_group_id: Option<u64>,
    pub connected: bool,
    pub last_error: Option<String>,
}

impl MultiplexerHostConnection {
    /// True when the remote host advertises multi-pane or multi-tab-group
    /// workspace layout structure (matching local multi-pane/multi-workspace
    /// mode in [`Editor::titlebar_tabs`]).
    pub(crate) fn has_structured_tab_groups(&self) -> bool {
        self.remote_tab_groups.len() > 1
            || self
                .remote_tab_groups
                .iter()
                .any(|g| g.layout.leaf_count() >= 2)
    }

    /// Whether remote tab group `g` should be visible in the title bar
    /// (matching local `titlebar_tabs` rules, including explicit
    /// `show_non_primary` tab groups).
    pub(crate) fn tab_group_is_visible(&self, g: &WireTabGroup) -> bool {
        let mut any_primary = false;
        let mut any_non_placeholder = false;
        for (_, bid) in g.layout.leaves() {
            if let Some(s) = self.remote_buffers.iter().find(|b| b.buf_id == bid) {
                let tier = titlebar_menu::remote_summary_tab_tier(s);
                if tier == titlebar_menu::BufferTabTier::Primary {
                    any_primary = true;
                }
                if tier != titlebar_menu::BufferTabTier::Placeholder {
                    any_non_placeholder = true;
                }
            }
        }
        any_primary || (g.show_non_primary && any_non_placeholder)
    }

    /// Preferred remote tab group to activate when switching to this host:
    /// the last group viewed on this client (if still present), else the
    /// host's active group, else the first visible tab group, else the first
    /// group.
    pub(crate) fn preferred_tab_group_id(&self) -> Option<u64> {
        if let Some(last) = self.last_active_remote_group_id
            && self.remote_tab_groups.iter().any(|g| g.id == last)
        {
            return Some(last);
        }
        self.remote_tab_groups
            .iter()
            .find(|g| g.active && self.tab_group_is_visible(g))
            .or_else(|| {
                self.remote_tab_groups
                    .iter()
                    .find(|g| self.tab_group_is_visible(g))
            })
            .or_else(|| self.remote_tab_groups.iter().find(|g| g.active))
            .or_else(|| self.remote_tab_groups.first())
            .map(|g| g.id)
    }
}

/// Internal events sent from background client/pair/blob workers into GPUI.
pub(crate) enum MultiplexerClientUiEvent {
    Client {
        conn_id: u64,
        event: MultiplexerClientEvent,
    },
    PairComplete {
        alias: String,
        url: String,
        token: String,
        pinned_fingerprint: Option<String>,
        host_name: String,
    },
    PairFailed {
        reason: String,
    },
    BlobReady {
        sha256: String,
        path: PathBuf,
    },
    BlobFailed {
        sha256: String,
    },
    TermUploadComplete {
        term_id: u64,
        host_alias: String,
        remote_paths: Vec<String>,
        errors: Vec<String>,
        skipped_dirs: usize,
    },
    ProseImageUploadComplete {
        local_buf_id: BufferId,
        host_alias: String,
        anchor: usize,
        uploaded: Vec<UploadedProseImage>,
        errors: Vec<String>,
    },
}

/// One image successfully uploaded from a client into a remote Writer buffer.
pub(crate) struct UploadedProseImage {
    pub filename: String,
    pub markdown_src: String,
    pub cached_blob_path: Option<PathBuf>,
    pub staged: bool,
}

/// Manager owned by [`Editor`] holding all remote host connections and remote
/// terminal snapshots.
#[derive(Default)]
pub(crate) struct MultiplexerClientManager {
    pub connections: HashMap<String, MultiplexerHostConnection>,
    pub remote_terminals: HashMap<u64, RemoteTerminalState>,
    /// Remote `SaveBufferAs` requests deferred until in-flight Jupiter OT text
    /// edits for `(host_alias, remote_buf_id)` are acknowledged by the host.
    pub pending_save_as: HashMap<(String, BufferId), String>,
    /// Active remote-focused host alias (`None` = hybrid local+remote mode).
    pub focused_host: Option<String>,
    /// One-shot flag set by `macros --attach`: auto-focuses the newly attached
    /// host and opens its first remote buffer once `BufferList` arrives.
    pub auto_focus_on_attach: bool,
    /// Pending `OpenFile` paths per host so `BufferAdded` automatically opens
    /// and switches to the newly opened remote file buffer.
    pending_open_files: HashMap<String, Vec<String>>,
    /// Count of requested `SpawnTerminal` calls per host so `BufferAdded`
    /// automatically opens and focuses the newly spawned remote terminal.
    pending_spawn_terminals: HashMap<String, usize>,
    /// Hosts with an in-flight `OpenMagit` request so `BufferAdded` for
    /// `*magit*` automatically opens/refreshes `host:*magit*`.
    pending_open_magit: HashSet<String>,
    /// Hosts with an in-flight `NewTabGroup` request so `TabGroupsUpdated`
    /// automatically switches the client into the newly created remote tab group.
    pending_new_tab_group: HashSet<String>,
    /// Hosts with an in-flight `SplitPane` request (`alias -> target group_id`)
    /// so `TabGroupsUpdated` automatically materializes/updates the split and
    /// focuses the newly created remote pane.
    pending_split_pane: HashMap<String, Option<u64>>,
    /// Pending `(line, col)` jump targets for remote files opened via Cmd+Click
    /// in a remote terminal, keyed by `(host_alias, remote_path)`.
    pending_remote_gotos: HashMap<(String, String), (usize, Option<usize>)>,
    tx: Option<futures::channel::mpsc::UnboundedSender<MultiplexerClientUiEvent>>,
    _drain: Option<Task<()>>,
    next_conn_id: u64,
    next_op_id: u64,
    next_term_req_id: u64,
    pending_blobs: HashSet<String>,
    /// `req_id -> local term_id` for in-flight `TermScroll` requests.
    pending_term_scrolls: HashMap<u64, u64>,
    /// `req_id -> local term_id` for in-flight `TermSearch` requests.
    pending_term_searches: HashMap<u64, u64>,
    /// `req_id -> local term_id` for in-flight `TermPromptNav` requests.
    pending_term_prompt_navs: HashMap<u64, u64>,
    /// `req_id -> (local term_id, row, col, purpose)` for in-flight `TermResolveLink`.
    pending_term_links: HashMap<u64, (u64, usize, usize, RemoteTermLinkPurpose)>,
    /// Last `(term_id, row, col, display_offset)` queried for hover link resolution.
    pub last_hover_link_query: Option<(u64, usize, usize, usize)>,
    /// `(host_alias, prompt_id)` for an active remote prompt shown locally.
    pub active_remote_prompt: Option<(String, u64)>,
    /// `(host_alias, transient_id, remote_buf_id)` for an active remote transient shown locally.
    pub active_remote_transient: Option<(String, u64, BufferId)>,
}

/// Why an in-flight `TermResolveLink` query was issued for a remote terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteTermLinkPurpose {
    Hover,
    Open,
    ContextMenu { seq: u64 },
}

impl MultiplexerClientManager {
    fn alloc_conn_id(&mut self) -> u64 {
        self.next_conn_id = self.next_conn_id.wrapping_add(1).max(1);
        self.next_conn_id
    }
    fn alloc_term_req_id(&mut self) -> u64 {
        self.next_term_req_id = self.next_term_req_id.wrapping_add(1).max(1);
        self.next_term_req_id
    }
    fn ensure_drain(
        &mut self,
        cx: &mut Context<Editor>,
    ) -> futures::channel::mpsc::UnboundedSender<MultiplexerClientUiEvent> {
        if let Some(tx) = &self.tx {
            return tx.clone();
        }
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let weak = cx.entity().downgrade();
        let task = cx.spawn(async move |_, cx| {
            drain_multiplexer_client(weak, rx, cx).await;
        });
        self.tx = Some(tx.clone());
        self._drain = Some(task);
        tx
    }

    fn alloc_op_id(&mut self) -> u64 {
        self.next_op_id = self.next_op_id.wrapping_add(1).max(1);
        self.next_op_id
    }

    pub(crate) fn remote_term_for_buffer(&self, name: &str) -> Option<&RemoteTerminalState> {
        self.remote_terminals
            .values()
            .find(|t| t.buffer_name == name)
    }
}

impl Drop for MultiplexerClientManager {
    fn drop(&mut self) {
        for conn in self.connections.values() {
            conn.handle.close();
        }
    }
}

async fn drain_multiplexer_client(
    editor: WeakEntity<Editor>,
    mut rx: futures::channel::mpsc::UnboundedReceiver<MultiplexerClientUiEvent>,
    cx: &mut AsyncApp,
) {
    while let Some(ev) = rx.next().await {
        let keep = editor
            .update(cx, |ed, cx| ed.handle_multiplexer_client_event(ev, cx))
            .is_ok();
        if !keep {
            break;
        }
    }
}

/// Validate a 64-hex-character SHA-256 blob digest and return its lowercase form.
fn normalize_blob_sha256(raw: &str) -> Option<String> {
    (raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| raw.to_ascii_lowercase())
}

/// Read a local file for upload, enforcing [`MAX_UPLOAD_BYTES`] and returning
/// `(filename, bytes)` or a user-facing error message.
fn read_upload_file(path: &Path, default_name: &str) -> Result<(String, Vec<u8>), String> {
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_name.into());
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_UPLOAD_BYTES as u64 => {
            return Err(format!(
                "'{filename}' exceeds {} MiB upload limit",
                MAX_UPLOAD_BYTES >> 20
            ));
        }
        Err(e) => return Err(format!("cannot read '{filename}': {e}")),
        Ok(_) => {}
    }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read '{filename}': {e}"))?;
    Ok((filename, bytes))
}

/// Format an upload progress echo message for one or more local file paths.
fn format_upload_status(files: &[PathBuf], plural_noun: &str, host_alias: &str) -> String {
    if files.len() == 1 {
        let label = files[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| files[0].to_string_lossy().into_owned());
        format!("Uploading {label} to {host_alias}...")
    } else {
        format!("Uploading {} {plural_noun} to {host_alias}...", files.len())
    }
}

/// Synchronize a remote proxy [`Document`]'s [`ProseDoc`] state with the host's
/// reported `major_mode`, attaching/detaching prose rendering cleanly while
/// preserving stashed prose preferences and buffer-local minor modes.
fn sync_remote_prose_mode(doc: &mut Document, major_mode: &str) {
    if is_prose_major_mode(major_mode) {
        if doc.prose.is_none() {
            let (view, prev_major, prev_major_lang) = match doc.prose_stash.take() {
                Some(stash) => (stash.view, stash.prev_major, stash.prev_major_lang),
                None => (
                    crate::prose::ProseView::default(),
                    doc.modes.major().to_string(),
                    doc.modes.active_language().map(str::to_string),
                ),
            };
            let mut pdoc = prosebuf::ProseDoc::new(prev_major, prev_major_lang, view);
            pdoc.sync(&doc.buffer.full_text());
            doc.prose = Some(Box::new(pdoc));
            let minors = doc.modes.minor_modes_cloned();
            let mut stack =
                crate::mode::ModeStack::with_major(crate::mode::Mode::new("prose-mode"));
            for m in minors {
                if m.name != "prose-text-mode" {
                    stack.push(m);
                }
            }
            doc.modes = stack;
        } else if let Some(p) = doc.prose.as_deref_mut() {
            p.sync(&doc.buffer.full_text());
        }
    } else if let Some(pdoc) = doc.prose.take() {
        let prev_major = if major_mode.trim().is_empty() {
            pdoc.prev_major.clone()
        } else {
            major_mode.trim().to_string()
        };
        let prev_major_lang = pdoc.prev_major_lang.clone();
        doc.prose_stash = Some(Box::new(prosebuf::ProseStash {
            view: pdoc.view,
            prev_major: prev_major.clone(),
            prev_major_lang: prev_major_lang.clone(),
        }));
        let minors = doc.modes.minor_modes_cloned();
        let mut stack = if prev_major == "fundamental" {
            crate::mode::ModeStack::fundamental()
        } else {
            let mut mode = crate::mode::Mode::new(prev_major.clone());
            if let Some(lang) = prev_major_lang {
                mode = mode.with_language(lang);
            } else if prev_major == "markdown" {
                mode = mode.with_language("markdown");
            }
            crate::mode::ModeStack::with_major(mode)
        };
        for m in minors {
            if m.name != "prose-text-mode" {
                stack.push(m);
            }
        }
        doc.modes = stack;
    }
}

impl Editor {
    // ── Public / Scheme-triggered client lifecycle ──────────────────────────

    /// Connect to a remote Macros multiplexer host (`url`) under local short name `alias`.
    /// Preserves any stored bearer token / certificate fingerprint in `hosts.json`
    /// when `token` or `pinned_fingerprint` is omitted (so reconnecting via `RET`
    /// in `*multiplexer*` never erases saved credentials!).
    pub(crate) fn multiplexer_connect(
        &mut self,
        alias: String,
        url: String,
        token: Option<String>,
        pinned_fingerprint: Option<String>,
        save_to_hosts: bool,
        cx: &mut Context<Self>,
    ) {
        let norm_url = match normalize_base_url(&url) {
            Ok(u) => u,
            Err(e) => {
                self.echo(format!("multiplexer: invalid URL: {e}"), cx);
                return;
            }
        };
        let alias = {
            let trimmed = alias.trim();
            if trimmed.is_empty() {
                default_alias_for_url(&norm_url)
            } else {
                trimmed.to_string()
            }
        };

        // Inherit stored token / fingerprint from `hosts.json` if not explicitly provided.
        let existing_saved = load_hosts(&multiplexer_state_dir())
            .into_iter()
            .find(|h| h.alias == alias || h.url == norm_url);
        let token = token
            .filter(|t| !t.is_empty())
            .or_else(|| existing_saved.as_ref().and_then(|s| s.token.clone()));
        let pinned_fingerprint = pinned_fingerprint.filter(|f| !f.is_empty()).or_else(|| {
            existing_saved
                .as_ref()
                .and_then(|s| s.cert_fingerprint.clone())
        });

        if let Some(old) = self.multiplexer_clients.connections.remove(&alias) {
            old.handle.close();
        }

        let conn_id = self.multiplexer_clients.alloc_conn_id();
        let tx = self.multiplexer_clients.ensure_drain(cx);
        let cfg = MultiplexerClientConfig {
            alias: alias.clone(),
            url: norm_url.clone(),
            token: token.clone(),
            pinned_fingerprint: pinned_fingerprint.clone(),
            client_name: default_client_name(),
        };
        let handle = MultiplexerClientHandle::spawn(cfg, move |event| {
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::Client { conn_id, event });
        });

        self.multiplexer_clients.connections.insert(
            alias.clone(),
            MultiplexerHostConnection {
                conn_id,
                alias: alias.clone(),
                url: norm_url.clone(),
                handle,
                client_id: 1,
                last_session_id: None,
                session: None,
                remote_buffers: Vec::new(),
                remote_tab_groups: Vec::new(),
                last_active_remote_group_id: None,
                connected: false,
                last_error: None,
            },
        );

        if save_to_hosts {
            let _ = upsert_host(
                &multiplexer_state_dir(),
                SavedHost {
                    alias: alias.clone(),
                    url: norm_url,
                    cert_fingerprint: pinned_fingerprint,
                    token,
                },
            );
        }

        self.echo(format!("multiplexer: connecting to {alias}…"), cx);
        self.multiplexer_ui_changed(cx);
    }

    /// Pair with a remote host using a `macros+pair://...` URI, save the
    /// returned persistent token to `hosts.json`, and connect immediately!
    pub(crate) fn multiplexer_pair_and_connect(
        &mut self,
        pair_uri_raw: String,
        alias_override: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let pair_uri = match parse_pair_uri(&pair_uri_raw) {
            Ok(p) => p,
            Err(e) => {
                self.echo(format!("multiplexer: invalid pairing URI: {e}"), cx);
                return;
            }
        };
        let tx = self.multiplexer_clients.ensure_drain(cx);
        let client_name = default_client_name();
        self.echo(
            format!("multiplexer: pairing with {}…", pair_uri.authority),
            cx,
        );

        std::thread::spawn(move || match pair_exchange(&pair_uri, &client_name) {
            Ok(resp) => {
                let alias = alias_override
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if !resp.host_name.trim().is_empty() {
                            resp.host_name.clone()
                        } else {
                            pair_uri.default_alias()
                        }
                    });
                let fp = resp.cert_fingerprint.or(pair_uri.fingerprint.clone());
                let _ = tx.unbounded_send(MultiplexerClientUiEvent::PairComplete {
                    alias,
                    url: pair_uri.base_url(),
                    token: resp.token.unwrap_or_default(),
                    pinned_fingerprint: fp,
                    host_name: resp.host_name,
                });
            }
            Err(reason) => {
                let _ = tx.unbounded_send(MultiplexerClientUiEvent::PairFailed { reason });
            }
        });
    }

    /// Disconnect from host `alias` and mark any open `alias:*` buffers disconnected.
    pub(crate) fn multiplexer_disconnect(&mut self, alias: &str, cx: &mut Context<Self>) {
        if let Some(conn) = self.multiplexer_clients.connections.remove(alias) {
            conn.handle.close();
            self.mark_host_docs_disconnected(alias, true);
            self.multiplexer_clients.pending_open_files.remove(alias);
            self.multiplexer_clients.pending_new_tab_group.remove(alias);
            self.multiplexer_clients.pending_split_pane.remove(alias);
            if self
                .multiplexer_clients
                .active_remote_prompt
                .as_ref()
                .is_some_and(|(a, _)| a == alias)
            {
                self.multiplexer_clients.active_remote_prompt = None;
            }
            if self
                .multiplexer_clients
                .active_remote_transient
                .as_ref()
                .is_some_and(|(a, _, _)| a == alias)
            {
                self.multiplexer_clients.active_remote_transient = None;
                self.transient = None;
            }
            if self.multiplexer_clients.focused_host.as_deref() == Some(alias) {
                self.multiplexer_clients.focused_host = None;
                self.multiplexer_clients.auto_focus_on_attach = false;
                self.set_mode_line_slot("multiplexer-focus".into(), String::new());
            }
            self.echo(format!("multiplexer: disconnected from {alias}"), cx);
            self.multiplexer_ui_changed(cx);
        }
    }

    /// Enable one-shot auto-focus + auto-open for a `macros --attach` launch.
    pub(crate) fn multiplexer_set_auto_focus_on_attach(&mut self, enabled: bool) {
        self.multiplexer_clients.auto_focus_on_attach = enabled;
    }

    /// True if a multiplexer client connection exists under `alias`.
    pub(crate) fn multiplexer_has_connection(&self, alias: &str) -> bool {
        self.multiplexer_clients.connections.contains_key(alias)
    }

    /// Silently clear remote-focused mode when explicitly switching back to
    /// local `Default` from the workspace switcher.
    pub(in crate::editor) fn multiplexer_clear_focused_host_quiet(&mut self) {
        if self.multiplexer_clients.focused_host.take().is_some() {
            self.multiplexer_clients.auto_focus_on_attach = false;
            self.set_mode_line_slot("multiplexer-focus".into(), String::new());
            self.publish_multiplexer_ui_snapshot();
        }
    }

    /// Enter remote-focused mode for `alias`, or exit back to hybrid mode (`None`).
    pub(crate) fn multiplexer_set_focused_host(
        &mut self,
        alias: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match alias {
            Some(target) => {
                if !self.multiplexer_clients.connections.contains_key(&target) {
                    self.echo(
                        format!("multiplexer: host '{target}' is not connected; cannot focus"),
                        cx,
                    );
                    return;
                }
                self.multiplexer_clients.focused_host = Some(target.clone());
                self.set_mode_line_slot(
                    "multiplexer-focus".into(),
                    format!("multiplexer:{target}"),
                );
                self.echo(
                    format!(
                        "multiplexer: remote-focused on {target} (C-x b / C-x C-f target {target}; M-x multiplexer-toggle-focus to exit)"
                    ),
                    cx,
                );
            }
            None => {
                let prev = self.multiplexer_clients.focused_host.take();
                self.multiplexer_clients.auto_focus_on_attach = false;
                self.set_mode_line_slot("multiplexer-focus".into(), String::new());
                if let Some(p) = prev {
                    self.echo(
                        format!(
                            "multiplexer: exited remote-focused mode for {p} (back to hybrid mode)"
                        ),
                        cx,
                    );
                } else {
                    self.echo("multiplexer: already in hybrid mode", cx);
                }
            }
        }
        self.multiplexer_ui_changed(cx);
        if self.active.name == "*Ibuffer*" {
            self.run_script("(ibuffer-refresh)", cx);
        }
    }

    /// Ask connected remote host `alias` to open `path`, then automatically open
    /// and switch to the remote buffer once advertised.
    pub(crate) fn multiplexer_open_remote_file(
        &mut self,
        alias: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        // If this path is already open on the remote host, switch straight to it.
        if let Some(existing) = conn
            .remote_buffers
            .iter()
            .find(|b| b.path.as_deref() == Some(trimmed) || b.name == trimmed)
            .map(|b| b.name.clone())
        {
            self.multiplexer_open_remote_buffer(alias, &existing, cx);
            return;
        }
        let handle = conn.handle.clone();
        self.multiplexer_clients
            .pending_open_files
            .entry(alias.to_string())
            .or_default()
            .push(trimmed.to_string());
        handle.send(ClientMsg::OpenFile {
            path: trimmed.to_string(),
        });
        self.echo(format!("multiplexer: opening {alias}:{trimmed}…"), cx);
    }

    /// Ensure a local proxy [`Document`] exists for `summary` on host `alias`,
    /// subscribing to it on the host if newly created. Returns the local proxy
    /// buffer name (`alias:remote_name`).
    fn ensure_remote_proxy_doc(
        &mut self,
        alias: &str,
        summary: &BufferSummary,
        connected: bool,
        handle: &MultiplexerClientHandle,
    ) -> String {
        let full_name = remote_buffer_name(alias, &summary.name);
        if self.active.name == full_name || self.inactive.iter().any(|d| d.name == full_name) {
            return full_name;
        }
        let mut doc = make_document(full_name.clone(), None, "");
        if summary.kind == BufferKind::Text {
            let hint = summary.path.as_deref().unwrap_or(&summary.name);
            attach_remote_language(&mut doc, hint);
            if is_prose_major_mode(&summary.major_mode) {
                sync_remote_prose_mode(&mut doc, &summary.major_mode);
            }
        }
        doc.read_only = summary.read_only || summary.kind == BufferKind::Special;
        doc.modified = summary.modified;
        if summary.kind == BufferKind::Special {
            doc.special = Some(summary.major_mode.clone());
        }
        doc.remote = Some(Box::new(RemoteDocHandle {
            host_alias: alias.to_string(),
            remote_buf_id: summary.buf_id,
            remote_name: summary.name.clone(),
            kind: summary.kind,
            rev: summary.rev,
            inflight: None,
            pending: Vec::new(),
            remote_peers: Vec::new(),
            disconnected: !connected,
            suppress_send: false,
            last_sent_scroll: None,
        }));
        let doc_id = doc.id;
        if summary.kind == BufferKind::Terminal {
            let term_id = REMOTE_TERM_ID_BIT | doc_id;
            self.multiplexer_clients.remote_terminals.insert(
                term_id,
                RemoteTerminalState::new(
                    term_id,
                    full_name.clone(),
                    alias.to_string(),
                    summary.buf_id,
                    WireTermSnapshot {
                        cols: 80,
                        rows: 24,
                        cursor_visible: true,
                        title: summary.name.clone(),
                        ..Default::default()
                    },
                ),
            );
        }
        self.inactive.push(doc);
        handle.send(ClientMsg::Subscribe {
            buf_id: summary.buf_id,
            last_seen_rev: None,
            viewport: None,
        });
        full_name
    }
}
