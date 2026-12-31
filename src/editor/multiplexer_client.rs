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

use super::*;
use crate::multiplexer::client::{
    MultiplexerClientConfig, MultiplexerClientEvent, MultiplexerClientHandle,
    default_alias_for_url, normalize_base_url, pair_exchange,
};
use crate::multiplexer::config::{
    AuthPolicyKind, SavedHost, SavedMultiplexerConfig, TransportMode, load_config, load_hosts,
    parse_pair_uri, upsert_host,
};
use crate::multiplexer::ot::{transform_batch, transform_pos};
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
pub(super) fn is_client_local_mx_command(name: &str) -> bool {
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
pub(super) fn is_remote_keybound_command(name: &str) -> bool {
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

/// Client-side state for a remote Terminal buffer (rendered by `TerminalElement`
/// without spawning a local PTY!).
#[derive(Debug, Clone)]
pub(crate) struct RemoteTerminalState {
    pub term_id: u64,
    pub buffer_name: String,
    pub host_alias: String,
    pub remote_buf_id: BufferId,
    pub snapshot: WireTermSnapshot,
    pub title: String,
    pub exited: bool,
    pub last_sent_size: Option<(u16, u16)>,
    /// Per-client scrollback offset (0 = live bottom; >0 = lines above bottom).
    pub display_offset: usize,
    /// Most recent `ClientMsg::TermScroll` request id in flight, so stale
    /// scrollback pages are ignored while anchored offset adjustments still accept
    /// the current page.
    pub latest_scroll_req_id: Option<u64>,
    /// Cached viewport rows fetched via `ClientMsg::TermScroll` when scrolled up.
    pub scrolled_lines: Option<Vec<WireTermRow>>,
    /// Cached OSC 133 prompt marks for the scrolled viewport.
    pub scrolled_prompt_marks: Vec<(usize, WireTermPromptMark)>,
    /// Active mouse text selection inside the visible remote viewport.
    pub selection: Option<crate::terminal::TermSelection>,
    /// Selection drag anchor `(row, col, side)` for mouse drag-selection.
    pub selection_anchor: Option<(usize, usize, crate::terminal::Side)>,
}

fn dim_rgb_u32(hex: u32) -> u32 {
    let r = (((hex >> 16) & 0xff) * 2 / 3) & 0xff;
    let g = (((hex >> 8) & 0xff) * 2 / 3) & 0xff;
    let b = ((hex & 0xff) * 2 / 3) & 0xff;
    (r << 16) | (g << 8) | b
}

impl RemoteTerminalState {
    pub(crate) fn new(
        term_id: u64,
        buffer_name: String,
        host_alias: String,
        remote_buf_id: BufferId,
        snapshot: WireTermSnapshot,
    ) -> Self {
        let title = snapshot.title.clone();
        let exited = snapshot.exited;
        Self {
            term_id,
            buffer_name,
            host_alias,
            remote_buf_id,
            snapshot,
            title,
            exited,
            last_sent_size: None,
            display_offset: 0,
            latest_scroll_req_id: None,
            scrolled_lines: None,
            scrolled_prompt_marks: Vec::new(),
            selection: None,
            selection_anchor: None,
        }
    }

    pub(crate) fn active_lines(&self) -> &[WireTermRow] {
        if self.display_offset > 0
            && let Some(lines) = self.scrolled_lines.as_deref()
        {
            return lines;
        }
        &self.snapshot.lines
    }

    pub(crate) fn active_prompt_marks(&self) -> &[(usize, WireTermPromptMark)] {
        if self.display_offset > 0 && self.scrolled_lines.is_some() {
            return &self.scrolled_prompt_marks;
        }
        &self.snapshot.prompt_marks
    }

    pub(crate) fn selection_start(&mut self, row: usize, col: usize, side: crate::terminal::Side) {
        self.selection_anchor = Some((row, col, side));
        self.selection = None;
    }

    pub(crate) fn selection_update(&mut self, row: usize, col: usize, side: crate::terminal::Side) {
        let Some((ar, ac, a_side)) = self.selection_anchor else {
            return;
        };
        if ar == row && ac == col && a_side == side {
            self.selection = None;
            return;
        }
        let cols = (self.snapshot.cols as usize).max(1);
        let (sr, sc, er, ec) = if (ar, ac) <= (row, col) {
            let start_c = if a_side == crate::terminal::Side::Right && ac + 1 < cols {
                ac + 1
            } else {
                ac
            };
            let end_c = if side == crate::terminal::Side::Left {
                col.saturating_sub(1)
            } else {
                col
            };
            (ar, start_c, row, end_c)
        } else {
            let start_c = if side == crate::terminal::Side::Right && col + 1 < cols {
                col + 1
            } else {
                col
            };
            let end_c = if a_side == crate::terminal::Side::Left {
                ac.saturating_sub(1)
            } else {
                ac
            };
            (row, start_c, ar, end_c)
        };
        if sr == er && ec < sc {
            self.selection = None;
            return;
        }
        self.selection = Some(crate::terminal::TermSelection {
            start_row: sr as i32,
            start_col: sc,
            end_row: er as i32,
            end_col: ec,
            is_block: false,
        });
    }

    pub(crate) fn selection_clear(&mut self) {
        self.selection = None;
        self.selection_anchor = None;
    }

    pub(crate) fn selection_text(&self) -> Option<String> {
        let sel = self.selection?;
        let rows = (self.snapshot.rows as usize).max(1);
        let cols = (self.snapshot.cols as usize).max(1);
        if sel.end_row < 0 || sel.start_row >= rows as i32 {
            return None;
        }
        let first = sel.start_row.max(0) as usize;
        let last = (sel.end_row as usize).min(rows - 1);
        let active = self.active_lines();
        let mut grid: Vec<Vec<char>> = vec![vec![' '; cols]; rows];
        for row_data in active {
            if row_data.row >= rows {
                continue;
            }
            let mut c = 0usize;
            for run in &row_data.runs {
                for ch in run.text.chars() {
                    let w = ch.width().unwrap_or(1).max(1);
                    if c < cols {
                        grid[row_data.row][c] = ch;
                    }
                    c += w;
                }
            }
        }
        let mut out_lines = Vec::new();
        for (r, row_chars) in grid.iter().enumerate().take(last + 1).skip(first) {
            let c0 = if sel.start_row == r as i32 {
                sel.start_col.min(cols)
            } else {
                0
            };
            let c1 = if sel.end_row == r as i32 {
                (sel.end_col + 1).min(cols)
            } else {
                cols
            };
            if c0 >= c1 {
                out_lines.push(String::new());
            } else {
                let s: String = row_chars[c0..c1].iter().collect();
                out_lines.push(s.trim_end_matches(' ').to_string());
            }
        }
        let text = out_lines.join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// Convert the cached wire terminal grid into a GPUI-renderable [`crate::terminal::TermSnapshot`],
    /// resolving ANSI 0..=15 palette indices against the client's local theme.
    pub(crate) fn to_term_snapshot(
        &self,
        default_fg: u32,
        default_bg: u32,
        ansi: &[u32; 16],
        bold_is_bright: bool,
        image_cache: &HashMap<PathBuf, CachedImage>,
    ) -> crate::terminal::TermSnapshot {
        let rows = (self.snapshot.rows as usize).max(1);
        let cols = (self.snapshot.cols as usize).max(1);
        let mut cells = Vec::new();
        for row in self.active_lines() {
            let row_idx = row.row;
            if row_idx >= rows {
                continue;
            }
            let mut col = 0usize;
            for run in &row.runs {
                let bold = (run.flags & 1) != 0;
                let italic = (run.flags & 2) != 0;
                let legacy_underline = (run.flags & 4) != 0;
                let dim = (run.flags & 8) != 0;
                let inverse = (run.flags & 16) != 0;
                let strikethrough = (run.flags & 32) != 0;

                let mut fg = if let Some(idx) = run.fg_ansi {
                    let eff = if bold_is_bright && bold && idx < 8 {
                        (idx + 8) as usize
                    } else {
                        (idx as usize).min(15)
                    };
                    ansi[eff]
                } else {
                    run.fg.unwrap_or(default_fg)
                };
                let mut bg_val = if let Some(idx) = run.bg_ansi {
                    ansi[(idx as usize).min(15)]
                } else {
                    run.bg.unwrap_or(default_bg)
                };
                let mut has_bg = run.bg_ansi.is_some() || run.bg.is_some();
                if inverse {
                    std::mem::swap(&mut fg, &mut bg_val);
                    has_bg = bg_val != default_bg;
                }
                if dim {
                    fg = dim_rgb_u32(fg);
                }
                let bg = has_bg.then_some(bg_val).filter(|&c| c != default_bg);
                let underline_style = if run.underline_style != 0 {
                    crate::terminal::TermUnderline::from_u8(run.underline_style)
                        .unwrap_or(crate::terminal::TermUnderline::Single)
                } else if legacy_underline {
                    crate::terminal::TermUnderline::Single
                } else {
                    crate::terminal::TermUnderline::None
                };

                for g in
                    unicode_segmentation::UnicodeSegmentation::graphemes(run.text.as_str(), true)
                {
                    let ch = g.chars().next().unwrap_or(' ');
                    let w = unicode_width::UnicodeWidthStr::width(g).clamp(1, 2);
                    let wide = w == 2;
                    let grapheme = (g.chars().count() > 1).then(|| g.to_string());
                    if ch != ' '
                        || grapheme.is_some()
                        || bg.is_some()
                        || underline_style != crate::terminal::TermUnderline::None
                        || strikethrough
                        || run.has_hyperlink
                    {
                        cells.push(crate::terminal::TermCell {
                            col,
                            row: row_idx,
                            ch,
                            grapheme,
                            fg,
                            bg,
                            bold,
                            italic,
                            underline_style,
                            underline_color: run.underline_color,
                            strikethrough,
                            has_hyperlink: run.has_hyperlink,
                            wide,
                        });
                    }
                    col += w;
                }
            }
        }

        let cursor = if self.display_offset == 0 && self.snapshot.cursor_visible {
            Some(crate::terminal::TermCursor {
                col: self.snapshot.cursor_col as usize,
                row: self.snapshot.cursor_row as usize,
                shape: u8_to_cursor_shape(self.snapshot.cursor_shape),
            })
        } else {
            None
        };

        let mut prompt_marks = vec![None; rows];
        for &(r, mark) in self.active_prompt_marks() {
            if r < rows {
                prompt_marks[r] = Some(match mark {
                    WireTermPromptMark::Prompt => crate::terminal::TermPromptMark::Prompt,
                    WireTermPromptMark::Success => crate::terminal::TermPromptMark::Success,
                    WireTermPromptMark::Failure { code } => {
                        crate::terminal::TermPromptMark::Failure(code)
                    }
                });
            }
        }

        let mut images = Vec::new();
        if self.display_offset == 0 && !self.snapshot.images.is_empty() {
            let blob_dir = multiplexer_cache_dir().join("blobs");
            for pl in &self.snapshot.images {
                let sha = pl.sha256.to_ascii_lowercase();
                let path = blob_dir.join(format!("{sha}.png"));
                if let Some(cached) = image_cache.get(&path) {
                    images.push(crate::terminal::TermImagePlacement {
                        image: cached.data.clone(),
                        row: pl.row,
                        col: pl.col,
                        columns: pl.columns,
                        rows: pl.rows,
                        pixel_width: if pl.pixel_width > 0 {
                            pl.pixel_width
                        } else {
                            cached.width
                        },
                        pixel_height: if pl.pixel_height > 0 {
                            pl.pixel_height
                        } else {
                            cached.height
                        },
                        cell_x_offset: 0,
                        cell_y_offset: 0,
                        z_index: pl.z_index,
                    });
                }
            }
        }

        crate::terminal::TermSnapshot {
            cols,
            rows,
            cells,
            row_line_sizes: vec![crate::terminal::TermLineSize::Single; rows],
            scaled_texts: Vec::new(),
            cursor,
            selection: self.selection,
            prompt_marks,
            images,
            display_offset: self.display_offset,
            scrollback_count: self.snapshot.scrollback_count,
        }
    }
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

/// Whether a remote buffer's `major_mode` names the Prose Writer buffer type.
pub(super) fn is_prose_major_mode(mode: &str) -> bool {
    matches!(
        mode.trim(),
        "prose-mode" | "prose" | "writer-mode" | "writer"
    )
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
    pub(super) fn multiplexer_clear_focused_host_quiet(&mut self) {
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

    fn build_window_layout_from_wire(
        wire: &WirePaneLayout,
        id_to_name: &HashMap<BufferId, String>,
        prev_panes: &[Pane],
        panes: &mut Vec<Pane>,
        max_pane_id: &mut usize,
    ) -> Option<WindowLayout> {
        match wire {
            WirePaneLayout::Leaf { pane_id, buf_id } => {
                let name = id_to_name.get(buf_id)?.clone();
                *max_pane_id = (*max_pane_id).max(*pane_id);
                let pane = if let Some(existing) = prev_panes
                    .iter()
                    .find(|p| p.id == *pane_id && p.buffer == name)
                {
                    existing.clone()
                } else {
                    Pane::new(*pane_id, name, 0, px(0.))
                };
                panes.push(pane);
                Some(WindowLayout::Leaf(*pane_id))
            }
            WirePaneLayout::Split {
                vertical,
                ratio,
                a,
                b,
            } => {
                let la = Self::build_window_layout_from_wire(
                    a,
                    id_to_name,
                    prev_panes,
                    panes,
                    max_pane_id,
                );
                let lb = Self::build_window_layout_from_wire(
                    b,
                    id_to_name,
                    prev_panes,
                    panes,
                    max_pane_id,
                );
                match (la, lb) {
                    (Some(a), Some(b)) => {
                        let r = if ratio.is_finite() {
                            ratio.clamp(0.1, 0.9)
                        } else {
                            0.5
                        };
                        let default_ratio = ((r - 0.5).abs() > 1e-4).then_some(r);
                        Some(WindowLayout::Split {
                            axis: SplitAxis::from_vertical(*vertical),
                            ratio: r,
                            default_ratio,
                            a: Box::new(a),
                            b: Box::new(b),
                        })
                    }
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }

    fn layout_matches_wire(
        layout: &WindowLayout,
        panes: &[Pane],
        wire: &WirePaneLayout,
        id_to_name: &HashMap<BufferId, String>,
    ) -> bool {
        match (layout, wire) {
            (WindowLayout::Leaf(pid), WirePaneLayout::Leaf { pane_id, buf_id }) => {
                *pid == *pane_id
                    && id_to_name.get(buf_id).is_some_and(|want| {
                        panes
                            .iter()
                            .find(|p| p.id == *pid)
                            .is_some_and(|p| p.buffer == *want)
                    })
            }
            (
                WindowLayout::Split {
                    axis, a: la, b: lb, ..
                },
                WirePaneLayout::Split {
                    vertical,
                    a: wa,
                    b: wb,
                    ..
                },
            ) => {
                axis.is_vertical() == *vertical
                    && Self::layout_matches_wire(la, panes, wa, id_to_name)
                    && Self::layout_matches_wire(lb, panes, wb, id_to_name)
            }
            _ => false,
        }
    }

    /// Open (or switch to) remote workspace tab group `group_id` on host
    /// `alias`, recreating its split-pane layout and subscribing to every
    /// buffer displayed in its panes while preserving local workspace tabs.
    pub(crate) fn multiplexer_open_remote_tab_group(
        &mut self,
        alias: &str,
        group_id: u64,
        focus_pane_id: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((connected, handle, group, summaries)) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .and_then(|c| {
                let g = c
                    .remote_tab_groups
                    .iter()
                    .find(|g| g.id == group_id)?
                    .clone();
                let mut map: HashMap<BufferId, BufferSummary> = HashMap::new();
                for (_, bid) in g.layout.leaves() {
                    if let Some(s) = c.remote_buffers.iter().find(|b| b.buf_id == bid) {
                        map.insert(bid, s.clone());
                    }
                }
                Some((c.connected, c.handle.clone(), g, map))
            })
        else {
            return false;
        };

        let mut id_to_name: HashMap<BufferId, String> = HashMap::new();
        for (bid, summary) in &summaries {
            let full = self.ensure_remote_proxy_doc(alias, summary, connected, &handle);
            id_to_name.insert(*bid, full);
        }
        if id_to_name.is_empty() {
            return false;
        }

        let existing_idx = self
            .workspace_tabs
            .iter()
            .position(|w| w.host.matches_remote_group(alias, group_id));

        // If this remote tab group is already materialized and its layout still
        // matches the host's layout, simply switch to it (preserving any local
        // scroll/cursor/resize adjustments) and focus `focus_pane_id` if given.
        if let Some(idx) = existing_idx {
            let matches = if idx == self.active_workspace_idx {
                Self::layout_matches_wire(&self.layout, &self.panes, &group.layout, &id_to_name)
            } else {
                let ws = &self.workspace_tabs[idx];
                Self::layout_matches_wire(&ws.layout, &ws.panes, &group.layout, &id_to_name)
            };
            if matches {
                if idx != self.active_workspace_idx {
                    self.swap_workspace_tab_state(idx);
                    self.sync_active_buffer_to_selected_pane(cx);
                }
                if let Some(pid) = focus_pane_id
                    && self.pane(pid).is_some()
                {
                    self.select_pane(pid, cx);
                }
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.last_active_remote_group_id = Some(group_id);
                }
                self.sync_tab_groups();
                self.publish_multiplexer_ui_snapshot();
                cx.notify();
                return true;
            }
        }

        // Snapshot previous panes from this remote tab group (if already materialized)
        // so matching panes preserve their cursor/scroll/history.
        let (prev_panes, prev_selected) = match existing_idx {
            Some(idx) if idx == self.active_workspace_idx => {
                self.save_selected_pane();
                (self.panes.clone(), Some(self.selected_pane))
            }
            Some(idx) => (
                self.workspace_tabs[idx].panes.clone(),
                Some(self.workspace_tabs[idx].selected_pane),
            ),
            None => (Vec::new(), None),
        };

        let mut new_panes = Vec::new();
        let mut max_pane_id = 0usize;
        let Some(new_layout) = Self::build_window_layout_from_wire(
            &group.layout,
            &id_to_name,
            &prev_panes,
            &mut new_panes,
            &mut max_pane_id,
        ) else {
            return false;
        };

        let selected_pane = focus_pane_id
            .filter(|&pid| new_layout.contains(pid))
            .or_else(|| prev_selected.filter(|&pid| new_layout.contains(pid)))
            .or_else(|| {
                new_layout
                    .contains(group.selected_pane)
                    .then_some(group.selected_pane)
            })
            .or_else(|| new_panes.first().map(|p| p.id))
            .unwrap_or(0);
        let zoomed_pane = if focus_pane_id.is_some() {
            None
        } else {
            group
                .zoomed_pane
                .filter(|&z| new_layout.leaves().len() > 1 && new_layout.contains(z))
        };

        let target_idx = if let Some(idx) = existing_idx {
            idx
        } else {
            let ws_id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.push(WorkspaceTab {
                id: ws_id,
                host: WorkspaceHost::RemoteTabGroup {
                    alias: alias.to_string(),
                    group_id,
                },
                panes: Vec::new(),
                layout: WindowLayout::Leaf(0),
                selected_pane: 0,
                zoomed_pane: None,
                last_pane: None,
                next_pane_id: 1,
                winner: winner::Winner::default(),
                show_non_primary: group.show_non_primary,
            });
            self.workspace_tabs.len() - 1
        };

        self.workspace_tabs[target_idx].show_non_primary = group.show_non_primary;
        if target_idx != self.active_workspace_idx {
            self.swap_workspace_tab_state(target_idx);
        }
        self.layout = new_layout;
        self.panes = new_panes;
        self.selected_pane = selected_pane;
        self.zoomed_pane = zoomed_pane;
        self.last_pane = None;
        self.next_pane_id = max_pane_id.saturating_add(1);
        self.pane_bounds.clear();
        self.pane_card_bounds.borrow_mut().clear();
        self.pane_drag = None;
        self.hovered_pane_title = None;
        self.hovered_pane_header = None;

        self.sync_active_buffer_to_selected_pane(cx);
        if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
            conn.last_active_remote_group_id = Some(group_id);
        }
        self.sync_buffers();
        self.publish_multiplexer_ui_snapshot();
        cx.notify();
        true
    }

    /// Next or previous visible remote tab group ID for `alias`, used by
    /// `next_workspace_tab` / `previous_workspace_tab` while viewing a remote host.
    pub(super) fn adjacent_remote_tab_group_id(
        &self,
        alias: &str,
        current_group_id: u64,
        step: isize,
    ) -> Option<u64> {
        let conn = self.multiplexer_clients.connections.get(alias)?;
        let ids: Vec<u64> = conn
            .remote_tab_groups
            .iter()
            .filter(|g| conn.tab_group_is_visible(g))
            .map(|g| g.id)
            .collect();
        if ids.len() <= 1 {
            return None;
        }
        let pos = ids
            .iter()
            .position(|&id| id == current_group_id)
            .unwrap_or(0);
        let next = (pos as isize + step).rem_euclid(ids.len() as isize) as usize;
        Some(ids[next])
    }

    /// Close a remote tab group pill: kills remote buffers exclusive to
    /// `group_id` (confirming first if any non-terminal buffer is modified),
    /// and removes the client's materialized workspace tab for `(alias, group_id)`.
    pub(crate) fn multiplexer_close_remote_tab_group(
        &mut self,
        alias: &str,
        group_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            return;
        };
        let Some(group) = conn.remote_tab_groups.iter().find(|g| g.id == group_id) else {
            return;
        };
        let mut closing_ids: Vec<BufferId> = Vec::new();
        for (_, bid) in group.layout.leaves() {
            if !closing_ids.contains(&bid) {
                closing_ids.push(bid);
            }
        }
        let other_ids: HashSet<BufferId> = conn
            .remote_tab_groups
            .iter()
            .filter(|g| g.id != group_id)
            .flat_map(|g| g.layout.leaves().into_iter().map(|(_, bid)| bid))
            .collect();
        let exclusive: Vec<(BufferId, String, bool)> = closing_ids
            .into_iter()
            .filter(|bid| !other_ids.contains(bid))
            .filter_map(|bid| {
                let s = conn.remote_buffers.iter().find(|b| b.buf_id == bid)?;
                let needs_confirm = s.modified && s.kind != BufferKind::Terminal;
                Some((bid, s.name.clone(), needs_confirm))
            })
            .collect();

        for (bid, remote_name, remote_modified) in &exclusive {
            let full_name = remote_buffer_name(alias, remote_name);
            let local_needs_confirm = self
                .doc(&full_name)
                .is_some_and(buffers::doc_needs_kill_confirm);
            if *remote_modified || local_needs_confirm {
                self.open_confirm(
                    &format!("Buffer {full_name} modified; kill on host anyway?"),
                    PendingAction::KillRemoteBuffer {
                        alias: alias.to_string(),
                        buf_id: *bid,
                        full_name,
                    },
                    cx,
                );
                return;
            }
        }

        // Remove any materialized remote workspace tab for `(alias, group_id)`
        // before killing its exclusive buffers.
        let neighbor_gid = self.adjacent_remote_tab_group_id(alias, group_id, -1);
        if let Some(ws_idx) = self
            .workspace_tabs
            .iter()
            .position(|w| w.host.matches_remote_group(alias, group_id))
        {
            if ws_idx == self.active_workspace_idx {
                if let Some(next_gid) = neighbor_gid {
                    self.multiplexer_open_remote_tab_group(alias, next_gid, None, cx);
                } else if let Some(local_id) = self.preferred_local_workspace_id() {
                    self.switch_workspace_tab(local_id, cx);
                }
            }
            if let Some(rm_idx) = self
                .workspace_tabs
                .iter()
                .position(|w| w.host.matches_remote_group(alias, group_id))
                && rm_idx != self.active_workspace_idx
            {
                self.workspace_tabs.remove(rm_idx);
                if rm_idx < self.active_workspace_idx {
                    self.active_workspace_idx -= 1;
                }
            }
        }

        let supports_close_tab_group = self.remote_host_supports_close_tab_group(alias);
        if supports_close_tab_group {
            if let Some(conn) = self.multiplexer_clients.connections.get(alias) {
                conn.handle.send(ClientMsg::CloseTabGroup {
                    tab_group_id: group_id,
                });
            }
            for (_, remote_name, _) in exclusive {
                let full_name = remote_buffer_name(alias, &remote_name);
                if self.has_buffer(&full_name) {
                    self.kill_buffer_named(&full_name, cx);
                }
            }
        } else {
            for (bid, remote_name, _) in exclusive {
                let full_name = remote_buffer_name(alias, &remote_name);
                self.multiplexer_kill_remote_buffer(alias, bid, &full_name, cx);
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Apply a fresh `tab_groups` snapshot from host `alias`, pruning deleted
    /// remote workspace tabs and refreshing the currently active remote tab
    /// group if its split layout changed on the host.
    pub(super) fn apply_remote_tab_groups_update(
        &mut self,
        alias: &str,
        tab_groups: Vec<WireTabGroup>,
        cx: &mut Context<Self>,
    ) {
        let prev_groups = if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
            std::mem::replace(&mut conn.remote_tab_groups, tab_groups)
        } else {
            return;
        };

        let live_ids: HashSet<u64> = self
            .multiplexer_clients
            .connections
            .get(alias)
            .map(|c| c.remote_tab_groups.iter().map(|g| g.id).collect())
            .unwrap_or_default();

        // Prune inactive materialized workspace tabs whose remote group was removed.
        let active_id = self
            .workspace_tabs
            .get(self.active_workspace_idx)
            .map(|w| w.id);
        self.workspace_tabs.retain(|w| {
            if Some(w.id) == active_id {
                return true;
            }
            !matches!(
                &w.host,
                WorkspaceHost::RemoteTabGroup {
                    alias: a,
                    group_id: gid,
                } if a == alias && !live_ids.contains(gid)
            )
        });
        if let Some(aid) = active_id
            && let Some(new_idx) = self.workspace_tabs.iter().position(|w| w.id == aid)
        {
            self.active_workspace_idx = new_idx;
        }

        // If the client just requested a new tab group on `alias`, switch into
        // the newly added tab group automatically. Prefer the highest newly
        // allocated group ID so any existing buffers promoted into tab groups
        // (with lower IDs) during the single->multi transition are skipped in
        // favor of the newly created tab group.
        if self.multiplexer_clients.pending_new_tab_group.remove(alias) {
            let prev_ids: HashSet<u64> = prev_groups.iter().map(|g| g.id).collect();
            let new_gid = self
                .multiplexer_clients
                .connections
                .get(alias)
                .and_then(|c| {
                    c.remote_tab_groups
                        .iter()
                        .filter(|g| !prev_ids.contains(&g.id))
                        .max_by_key(|g| g.id)
                        .or_else(|| c.remote_tab_groups.last())
                        .map(|g| g.id)
                });
            if let Some(gid) = new_gid {
                self.multiplexer_open_remote_tab_group(alias, gid, None, cx);
                return;
            }
        }

        // If the client just requested a split pane on `alias`, materialize /
        // refresh that remote tab group and focus the newly created pane.
        if let Some(target_gid_hint) = self.multiplexer_clients.pending_split_pane.remove(alias) {
            let active_remote_buf_id = self
                .active
                .remote
                .as_deref()
                .filter(|r| r.host_alias == alias)
                .map(|r| r.remote_buf_id);
            let split_target = self
                .multiplexer_clients
                .connections
                .get(alias)
                .and_then(|c| {
                    let group = target_gid_hint
                        .and_then(|gid| c.remote_tab_groups.iter().find(|g| g.id == gid))
                        .or_else(|| {
                            // Prefer a multi-pane group containing the active
                            // remote buffer whose leaf count grew (handles
                            // promoting an unattached buffer and splitting it).
                            active_remote_buf_id.and_then(|bid| {
                                c.remote_tab_groups.iter().find(|g| {
                                    g.layout.leaf_count() >= 2
                                        && g.layout.find_buffer_pane(bid).is_some()
                                        && prev_groups.iter().find(|p| p.id == g.id).is_none_or(
                                            |p| {
                                                g.layout.leaf_count() > p.layout.leaf_count()
                                                    || p.layout != g.layout
                                            },
                                        )
                                })
                            })
                        })
                        .or_else(|| {
                            // Next prefer any group that gained panes.
                            c.remote_tab_groups.iter().find(|g| {
                                g.layout.leaf_count() >= 2
                                    && prev_groups.iter().find(|p| p.id == g.id).is_none_or(|p| {
                                        g.layout.leaf_count() > p.layout.leaf_count()
                                    })
                            })
                        })
                        .or_else(|| {
                            c.remote_tab_groups.iter().find(|g| {
                                prev_groups
                                    .iter()
                                    .find(|p| p.id == g.id)
                                    .is_none_or(|p| p.layout != g.layout)
                            })
                        })
                        .or_else(|| {
                            active_remote_buf_id.and_then(|bid| {
                                c.remote_tab_groups
                                    .iter()
                                    .find(|g| g.layout.find_buffer_pane(bid).is_some())
                            })
                        })
                        .or_else(|| c.remote_tab_groups.first())?;
                    let prev_group = prev_groups.iter().find(|p| p.id == group.id);
                    let new_pane_id = if let Some(prev) = prev_group {
                        let prev_pane_ids: HashSet<usize> = prev
                            .layout
                            .leaves()
                            .into_iter()
                            .map(|(pid, _)| pid)
                            .collect();
                        group
                            .layout
                            .leaves()
                            .into_iter()
                            .map(|(pid, _)| pid)
                            .find(|pid| !prev_pane_ids.contains(pid))
                            .or(Some(group.selected_pane))
                    } else {
                        Some(group.selected_pane)
                    };
                    Some((group.id, new_pane_id))
                });
            if let Some((gid, focus_pid)) = split_target {
                self.multiplexer_open_remote_tab_group(alias, gid, focus_pid, cx);
                return;
            }
        }

        // If the client is currently viewing a remote tab group for `alias`:
        if let Some((active_alias, active_gid)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
            && active_alias == alias
        {
            if live_ids.contains(&active_gid) {
                let layout_changed = {
                    let prev_layout = prev_groups
                        .iter()
                        .find(|g| g.id == active_gid)
                        .map(|g| &g.layout);
                    let cur_layout = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .and_then(|c| c.remote_tab_groups.iter().find(|g| g.id == active_gid))
                        .map(|g| &g.layout);
                    prev_layout != cur_layout
                };
                if layout_changed {
                    self.multiplexer_open_remote_tab_group(alias, active_gid, None, cx);
                }
            } else {
                // Active remote tab group was closed on the host -> move to another
                // group on the host (if any), else return to local workspace, and
                // drop the stale remote workspace tab.
                let fallback_gid = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .and_then(MultiplexerHostConnection::preferred_tab_group_id);
                let switched = if let Some(next_gid) = fallback_gid {
                    self.multiplexer_open_remote_tab_group(alias, next_gid, None, cx)
                } else {
                    false
                };
                if !switched && let Some(local_id) = self.preferred_local_workspace_id() {
                    self.switch_workspace_tab(local_id, cx);
                }
                if let Some(rm_idx) = self
                    .workspace_tabs
                    .iter()
                    .position(|w| w.host.matches_remote_group(alias, active_gid))
                    && rm_idx != self.active_workspace_idx
                {
                    self.workspace_tabs.remove(rm_idx);
                    if rm_idx < self.active_workspace_idx {
                        self.active_workspace_idx -= 1;
                    }
                }
            }
        } else if let Some(active_buf_id) = self
            .active
            .remote
            .as_deref()
            .filter(|r| r.host_alias == alias)
            .map(|r| r.remote_buf_id)
        {
            // Client is viewing a remote buffer on `alias` in single-pane mode
            // (`RemoteHost`) and the host just gained structured tab groups
            // (a split layout or multiple tab groups).
            let newly_structured_gid = self
                .multiplexer_clients
                .connections
                .get(alias)
                .filter(|c| c.has_structured_tab_groups())
                .and_then(|c| {
                    let g = c
                        .remote_tab_groups
                        .iter()
                        .find(|g| g.layout.find_buffer_pane(active_buf_id).is_some())?;
                    let prev_had_structured = prev_groups.len() > 1
                        || prev_groups.iter().any(|p| p.layout.leaf_count() >= 2);
                    let prev_group = prev_groups.iter().find(|p| p.id == g.id);
                    let prev_leaves = prev_group.map(|p| p.layout.leaf_count()).unwrap_or(1);
                    (!prev_had_structured
                        || prev_group.is_none()
                        || (g.layout.leaf_count() >= 2 && g.layout.leaf_count() > prev_leaves))
                        .then_some(g.id)
                });
            if let Some(gid) = newly_structured_gid {
                self.multiplexer_open_remote_tab_group(alias, gid, None, cx);
            }
        }
    }

    /// Synchronize the active remote text/special buffer's scroll position to
    /// the connected host so scrolling on the client updates the server's view.
    pub(super) fn multiplexer_client_sync_active_scroll(&mut self) {
        let Some((alias, buf_id, prev_scroll)) = self
            .active
            .remote
            .as_deref()
            .map(|r| (r.host_alias.clone(), r.remote_buf_id, r.last_sent_scroll))
        else {
            return;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return;
        }
        let lh = f32::from(self.line_height).max(1.0);
        let top_line = (f32::from(self.active.scroll_offset) / lh).max(0.0);
        let h_scroll = (!self.word_wrap).then(|| f32::from(self.h_scroll_offset).max(0.0));
        if let Some((prev_top, prev_h)) = prev_scroll
            && (prev_top - top_line).abs() < 0.001
            && prev_h
                .zip(h_scroll)
                .is_none_or(|(a, b)| (a - b).abs() < 0.5)
            && prev_h.is_some() == h_scroll.is_some()
        {
            return;
        }
        if let Some(r) = self.active.remote.as_deref_mut() {
            r.last_sent_scroll = Some((top_line, h_scroll));
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        let pane_id = tab_group_id.map(|_| self.selected_pane);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::BufferScroll {
                buf_id,
                tab_group_id,
                pane_id,
                top_line,
                h_scroll,
            });
        }
    }

    /// Synchronize a remote Hex or Grid pane's scroll position to the host.
    pub(super) fn multiplexer_client_sync_pane_scroll(&mut self, pane_id: usize) {
        let Some(buf_name) = self.pane(pane_id).map(|p| p.buffer.clone()) else {
            return;
        };
        let Some((alias, buf_id, prev_scroll, top_line, h_scroll)) =
            self.doc_by_name(&buf_name).and_then(|d| {
                let r = d.remote.as_deref()?;
                let (top_line, h_scroll) = if let Some(h) = d.hex.as_deref() {
                    (h.view.top as f32, None)
                } else if let Some(p) = d.prose.as_deref() {
                    (p.view.scroll_y, None)
                } else {
                    let g = d.grid.as_deref()?;
                    (g.view.scroll_y as f32, Some(g.view.scroll_x as f32))
                };
                Some((
                    r.host_alias.clone(),
                    r.remote_buf_id,
                    r.last_sent_scroll,
                    top_line,
                    h_scroll,
                ))
            })
        else {
            return;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return;
        }
        if let Some((prev_top, prev_h)) = prev_scroll
            && (prev_top - top_line).abs() < 0.001
            && prev_h
                .zip(h_scroll)
                .is_none_or(|(a, b)| (a - b).abs() < 0.5)
            && prev_h.is_some() == h_scroll.is_some()
        {
            return;
        }
        if let Some(doc) =
            self.doc_by_id_mut(self.doc_by_name(&buf_name).map(|d| d.id).unwrap_or(0))
            && let Some(r) = doc.remote.as_deref_mut()
        {
            r.last_sent_scroll = Some((top_line, h_scroll));
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::BufferScroll {
                buf_id,
                tab_group_id,
                pane_id: tab_group_id.map(|_| pane_id),
                top_line,
                h_scroll,
            });
        }
    }

    /// Forward an `M-x` or keybound Scheme command to the connected remote
    /// host when viewing a remote buffer on a host with `can_eval_commands`.
    /// Returns `true` if forwarded to the server.
    pub(super) fn multiplexer_client_eval_command(
        &mut self,
        command: &str,
        args: Vec<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some((alias, remote_buf_id)) = self
            .active
            .remote
            .as_deref()
            .map(|r| (r.host_alias.clone(), r.remote_buf_id))
        else {
            return false;
        };
        let can_eval = self
            .multiplexer_clients
            .connections
            .get(&alias)
            .is_some_and(|c| {
                c.connected
                    && c.session.as_ref().is_some_and(|s| {
                        s.permissions.can_eval_commands
                            && s.capabilities.iter().any(|cap| cap == "tab_groups")
                    })
            });
        if !can_eval {
            return false;
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::EvalCommand {
                command: trimmed.to_string(),
                args,
                buf_id: Some(remote_buf_id),
                tab_group_id,
            });
            cx.notify();
            return true;
        }
        false
    }

    /// True if connected host `alias` advertises `"tab_groups"` and permits edits.
    pub(super) fn remote_host_supports_tab_groups(&self, alias: &str) -> bool {
        self.multiplexer_clients
            .connections
            .get(alias)
            .is_some_and(|c| {
                c.connected
                    && c.session.as_ref().is_some_and(|s| {
                        s.permissions.can_edit
                            && s.capabilities.iter().any(|cap| cap == "tab_groups")
                    })
            })
    }

    /// True if connected host `alias` advertises `"close_tab_group"` and permits edits.
    pub(super) fn remote_host_supports_close_tab_group(&self, alias: &str) -> bool {
        self.multiplexer_clients
            .connections
            .get(alias)
            .is_some_and(|c| {
                c.connected
                    && c.session.as_ref().is_some_and(|s| {
                        s.permissions.can_edit
                            && s.capabilities.iter().any(|cap| cap == "close_tab_group")
                    })
            })
    }

    /// Forward a split-pane action to the connected remote host when the active
    /// (or specified) pane displays a remote buffer on a `"tab_groups"`-capable
    /// host. Returns `true` if forwarded to the server.
    pub(super) fn multiplexer_client_split_pane(
        &mut self,
        pane_id: Option<usize>,
        axis: SplitAxis,
        ratio: Option<f32>,
        action: Option<&str>,
    ) -> bool {
        let remote_info = pane_id
            .and_then(|pid| self.pane(pid).map(|p| p.buffer.as_str()))
            .and_then(|name| self.doc_by_name(name))
            .unwrap_or(&self.active)
            .remote
            .as_deref()
            .map(|r| (r.host_alias.clone(), r.remote_buf_id));
        let Some((alias, buf_id)) = remote_info else {
            return false;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return false;
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        self.multiplexer_clients
            .pending_split_pane
            .insert(alias.clone(), tab_group_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::SplitPane {
                tab_group_id,
                pane_id: tab_group_id.and(pane_id),
                buf_id: Some(buf_id),
                vertical: axis.is_vertical(),
                ratio,
                action: action.map(str::to_string),
            });
            return true;
        }
        false
    }

    /// Forward a close-pane action to the connected remote host when inside a
    /// materialized remote tab group with multiple panes.
    pub(super) fn multiplexer_client_close_pane(&mut self, pane_id: usize) -> bool {
        let Some((alias, gid)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
        else {
            return false;
        };
        if self.layout.leaves().len() < 2 || !self.remote_host_supports_tab_groups(&alias) {
            return false;
        }
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::ClosePane {
                tab_group_id: Some(gid),
                pane_id,
            });
            return true;
        }
        false
    }

    /// Forward a new-tab-group request (`+` button or `+` hold-click menu) to
    /// the connected remote host when viewing a remote buffer. Returns `true`
    /// if forwarded to the server.
    pub(super) fn multiplexer_client_new_tab_group(
        &mut self,
        action: &NewBufferMenuAction,
        dir: Option<&Path>,
    ) -> bool {
        let Some(alias) = self.active.remote.as_deref().map(|r| r.host_alias.clone()) else {
            return false;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return false;
        }
        let (act, arg) = match action {
            NewBufferMenuAction::Terminal => ("terminal".to_string(), None),
            NewBufferMenuAction::NewEmptyBuffer => ("empty".to_string(), None),
            NewBufferMenuAction::NewGridBuffer => ("grid".to_string(), None),
            NewBufferMenuAction::NewProseBuffer => ("prose".to_string(), None),
            NewBufferMenuAction::Scratch => ("scratch".to_string(), None),
            NewBufferMenuAction::Welcome => ("welcome".to_string(), None),
            NewBufferMenuAction::TermProgram(prog) => ("program".to_string(), Some(prog.clone())),
            NewBufferMenuAction::Command { name, .. } => {
                ("command".to_string(), Some(name.clone()))
            }
        };
        self.multiplexer_clients
            .pending_new_tab_group
            .insert(alias.clone());
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::NewTabGroup {
                action: Some(act),
                arg,
                directory: dir.map(|p| p.to_string_lossy().into_owned()),
            });
            return true;
        }
        false
    }

    /// If connected host `alias` advertises structured tab groups and
    /// `remote_name` is displayed in one of them, switch into that remote tab
    /// group and focus its pane. Returns `true` when handled.
    pub(super) fn multiplexer_open_remote_buffer_in_structured_group(
        &mut self,
        alias: &str,
        remote_name: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let group_hit = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected && c.has_structured_tab_groups())
            .and_then(|c| {
                let bid = c
                    .remote_buffers
                    .iter()
                    .find(|b| b.name == remote_name)
                    .map(|b| b.buf_id)?;
                let cur_gid = self
                    .active_remote_tab_group()
                    .filter(|(a, _)| *a == alias)
                    .map(|(_, g)| g);
                // Prefer the currently active remote tab group if it contains
                // this buffer, else the host's active group, else first match.
                if let Some(gid) = cur_gid
                    && let Some(pid) = c
                        .remote_tab_groups
                        .iter()
                        .find(|g| g.id == gid)
                        .and_then(|g| g.layout.find_buffer_pane(bid))
                {
                    return Some((gid, pid));
                }
                c.remote_tab_groups
                    .iter()
                    .filter_map(|g| g.layout.find_buffer_pane(bid).map(|pid| (g, pid)))
                    .min_by_key(|(g, _)| !g.active)
                    .map(|(g, pid)| (g.id, pid))
            });
        group_hit.is_some_and(|(group_id, pane_id)| {
            self.multiplexer_open_remote_tab_group(alias, group_id, Some(pane_id), cx)
        })
    }

    /// Open (or switch to) a remote buffer `remote_name` on connected host `alias`.
    /// When the host has structured tab groups and `remote_name` belongs to one
    /// of them, activates that remote tab group (preserving its split-pane
    /// layout) and focuses the pane displaying `remote_name`. Otherwise opens
    /// the buffer inside a dedicated [`WorkspaceHost::RemoteHost`] workspace tab
    /// for `alias` so local workspace tabs and split panes are never overwritten.
    pub(crate) fn multiplexer_open_remote_buffer(
        &mut self,
        alias: &str,
        remote_name: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.suppress_tab_group_shift {
            if self.multiplexer_open_remote_buffer_in_structured_group(alias, remote_name, cx) {
                return;
            }
            let Some((handle, connected, summary)) = self
                .multiplexer_clients
                .connections
                .get(alias)
                .and_then(|conn| {
                    let s = conn
                        .remote_buffers
                        .iter()
                        .find(|b| b.name == remote_name)?
                        .clone();
                    Some((conn.handle.clone(), conn.connected, s))
                })
            else {
                if !self.multiplexer_clients.connections.contains_key(alias) {
                    self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
                } else {
                    self.echo(
                        format!("multiplexer: remote buffer '{remote_name}' not found on {alias}"),
                        cx,
                    );
                }
                return;
            };
            let full_name = self.ensure_remote_proxy_doc(alias, &summary, connected, &handle);
            self.switch_to_remote_host_workspace(alias, &full_name, cx);
            self.publish_multiplexer_ui_snapshot();
            cx.notify();
            return;
        }
        self.multiplexer_open_remote_buffer_in_current_pane(alias, remote_name, cx);
    }

    /// Open (or switch to) remote buffer `remote_name` on host `alias` inside
    /// the currently selected pane without shifting to a remote tab group.
    pub(crate) fn multiplexer_open_remote_buffer_in_current_pane(
        &mut self,
        alias: &str,
        remote_name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        let Some(summary) = conn
            .remote_buffers
            .iter()
            .find(|b| b.name == remote_name)
            .cloned()
        else {
            self.echo(
                format!("multiplexer: remote buffer '{remote_name}' not found on {alias}"),
                cx,
            );
            return;
        };
        let full_name = remote_buffer_name(alias, &summary.name);

        // If already open locally, just switch to it!
        if self.active.name == full_name || self.inactive.iter().any(|d| d.name == full_name) {
            self.switch_to_buffer_in_current_pane(&full_name, true, cx);
            return;
        }

        let handle = conn.handle.clone();
        let connected = conn.connected;
        let full_name = self.ensure_remote_proxy_doc(alias, &summary, connected, &handle);
        self.switch_to_buffer_in_current_pane(&full_name, true, cx);
        self.publish_multiplexer_ui_snapshot();
        cx.notify();
    }

    /// Request a rename of remote buffer `buf_id` on connected host `alias`.
    pub(crate) fn multiplexer_rename_remote_buffer(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        new_name: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            self.echo("Empty buffer name", cx);
            return;
        }
        let Some(conn) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected)
        else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        conn.handle.send(ClientMsg::RenameBuffer {
            buf_id,
            name: trimmed.to_string(),
        });
        self.echo(format!("multiplexer: renaming buffer on {alias}…"), cx);
    }

    /// Request a save of remote buffer `buf_id` on connected host `alias`.
    pub(crate) fn multiplexer_save_remote_buffer(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected)
        else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        conn.handle.send(ClientMsg::SaveBuffer { buf_id });
        self.echo(format!("multiplexer: saving buffer on {alias}…"), cx);
    }

    /// Kill remote buffer `buf_id` on connected host `alias` and close any local
    /// proxy buffer mirroring it.
    pub(crate) fn multiplexer_kill_remote_buffer(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        full_name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected)
        else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        conn.handle.send(ClientMsg::KillBuffer { buf_id });
        if self.has_buffer(full_name) {
            self.kill_buffer_named(full_name, cx);
        }
        self.echo(format!("multiplexer: killed {full_name} on host"), cx);
    }

    // ── Local -> Remote forwarding hooks ────────────────────────────────────

    /// Called by `apply_tracked_replace` when the local user edits a remote Text buffer.
    /// Uses single-in-flight Jupiter OT: at most one unacknowledged `TextEdit` is
    /// in flight per buffer; additional edits accumulate in `pending` and flush on ACK.
    pub(super) fn multiplexer_client_on_local_text_edit(
        &mut self,
        doc_id: BufferId,
        start: usize,
        old_end: usize,
        inserted: &str,
    ) {
        let Some(doc) = self.doc_by_id(doc_id) else {
            return;
        };
        let Some(remote) = doc.remote.as_deref() else {
            return;
        };
        if remote.suppress_send || remote.kind != BufferKind::Text || remote.disconnected {
            return;
        }
        let alias = remote.host_alias.clone();
        let remote_buf_id = remote.remote_buf_id;
        let base_rev = remote.rev;
        let has_inflight = remote.inflight.is_some();
        let edit = ByteEdit::new(start, old_end, inserted);

        if has_inflight {
            if let Some(doc_mut) = self.doc_by_id_mut(doc_id)
                && let Some(r) = doc_mut.remote.as_deref_mut()
            {
                r.pending.push(edit);
            }
            return;
        }

        let op_id = self.multiplexer_clients.alloc_op_id();
        if let Some(doc_mut) = self.doc_by_id_mut(doc_id)
            && let Some(r) = doc_mut.remote.as_deref_mut()
        {
            r.inflight = Some((op_id, vec![edit.clone()]));
        }
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::TextEdit {
                buf_id: remote_buf_id,
                base_rev,
                client_op_id: op_id,
                edits: vec![edit],
            });
        }
    }

    /// Forward a keystroke in a remote Special buffer to the host as `SpecialAction`.
    /// Returns `true` if handled (the active buffer is a remote Special buffer).
    pub(super) fn multiplexer_client_handle_special_key(&mut self, chord: &str) -> bool {
        let Some(remote) = self.active.remote.as_deref() else {
            return false;
        };
        if remote.kind != BufferKind::Special {
            return false;
        }
        let alias = remote.host_alias.clone();
        let buf_id = remote.remote_buf_id;
        let point = self.point();
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::SpecialAction {
                buf_id,
                point,
                action: SpecialInput::Key {
                    chord: chord.to_string(),
                },
            });
            return true;
        }
        false
    }

    /// Forward a Grid mutation from the local client to the remote host.
    #[allow(dead_code)]
    pub(crate) fn multiplexer_client_send_grid_op(
        &mut self,
        doc_id: BufferId,
        op: GridMutation,
    ) -> bool {
        let Some(doc) = self.doc_by_id(doc_id) else {
            return false;
        };
        let Some(remote) = doc.remote.as_deref() else {
            return false;
        };
        if remote.kind != BufferKind::Grid {
            return false;
        }
        let alias = remote.host_alias.clone();
        let buf_id = remote.remote_buf_id;
        let base_rev = remote.rev;
        let client_op_id = self.multiplexer_clients.alloc_op_id();
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::GridOp {
                buf_id,
                base_rev,
                client_op_id,
                op,
            });
            return true;
        }
        false
    }

    /// Forward a Hex mutation from the local client to the remote host.
    #[allow(dead_code)]
    pub(crate) fn multiplexer_client_send_hex_edit(
        &mut self,
        doc_id: BufferId,
        op: HexMutation,
    ) -> bool {
        let Some(doc) = self.doc_by_id(doc_id) else {
            return false;
        };
        let Some(remote) = doc.remote.as_deref() else {
            return false;
        };
        if remote.kind != BufferKind::Hex {
            return false;
        }
        let alias = remote.host_alias.clone();
        let buf_id = remote.remote_buf_id;
        let base_rev = remote.rev;
        let client_op_id = self.multiplexer_clients.alloc_op_id();
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::HexEdit {
                buf_id,
                base_rev,
                client_op_id,
                op,
            });
            return true;
        }
        false
    }

    /// Forward raw key bytes to a remote terminal (`BIN_TAG_TERM_INPUT`),
    /// clearing any local selection and snapping back from scrollback.
    pub(super) fn multiplexer_client_send_term_input(
        &mut self,
        term_id: u64,
        bytes: Vec<u8>,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return false;
        };
        let was_scrolled = rt.display_offset > 0;
        rt.selection_clear();
        rt.display_offset = 0;
        rt.latest_scroll_req_id = None;
        rt.scrolled_lines = None;
        rt.scrolled_prompt_marks.clear();
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            if was_scrolled {
                conn.handle.send(ClientMsg::TermScroll {
                    buf_id: remote_buf_id,
                    req_id: 0,
                    display_offset: 0,
                });
            }
            conn.handle.send_term_input(remote_buf_id, bytes);
            return true;
        }
        false
    }

    /// Forward pasted text to a remote terminal, using `ClientMsg::TermPaste`
    /// when the host supports it so the host PTY wraps the text in bracketed
    /// paste markers (Mode 2004) when active, and falling back to raw bytes on
    /// older hosts.
    pub(super) fn multiplexer_client_send_term_paste(
        &mut self,
        term_id: u64,
        text: String,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return false;
        };
        rt.selection_clear();
        rt.display_offset = 0;
        rt.latest_scroll_req_id = None;
        rt.scrolled_lines = None;
        rt.scrolled_prompt_marks.clear();
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            let supports_paste = conn
                .session
                .as_ref()
                .is_some_and(|s| s.capabilities.iter().any(|c| c == "term_paste"));
            if supports_paste {
                conn.handle.send(ClientMsg::TermPaste {
                    buf_id: remote_buf_id,
                    text,
                });
            } else {
                conn.handle
                    .send_term_input(remote_buf_id, text.into_bytes());
            }
            return true;
        }
        false
    }

    /// Forward a pointer event into a remote terminal when mouse tracking is active.
    pub(super) fn multiplexer_client_send_term_mouse(
        &self,
        term_id: u64,
        button: rustty::MouseButton,
        kind: rustty::MouseEventKind,
        col: usize,
        row: usize,
        modifiers: rustty::KeyModifiers,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        if rt.exited || rt.snapshot.modes.mouse_tracking == 0 {
            return false;
        }
        let Some(conn) = self.multiplexer_clients.connections.get(&rt.host_alias) else {
            return false;
        };
        let (btn, ev, mods) = rustty_mouse_to_wire(button, kind, modifiers);
        conn.handle.send(ClientMsg::TermMouse {
            buf_id: rt.remote_buf_id,
            button: btn,
            kind: ev,
            col,
            row,
            modifiers: mods,
        });
        true
    }

    /// Forward focus in/out (`CSI I` / `CSI O`) to a remote terminal when Mode 1004 is enabled.
    pub(super) fn multiplexer_client_send_term_focus(&self, term_id: u64, focused: bool) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        if rt.exited || !rt.snapshot.modes.focus_events {
            return false;
        }
        let Some(conn) = self.multiplexer_clients.connections.get(&rt.host_alias) else {
            return false;
        };
        conn.handle.send(ClientMsg::TermFocus {
            buf_id: rt.remote_buf_id,
            focused,
        });
        true
    }

    /// Scroll a remote terminal's per-client viewport by `delta` lines (positive = older).
    pub(super) fn multiplexer_client_scroll_term(
        &mut self,
        term_id: u64,
        delta: i32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let max_off = rt.snapshot.scrollback_count;
        let next =
            (rt.display_offset as isize + delta as isize).clamp(0, max_off as isize) as usize;
        self.multiplexer_client_set_term_offset(term_id, next, cx);
        true
    }

    /// Set a remote terminal's per-client `display_offset`, requesting rows from the host when > 0.
    pub(super) fn multiplexer_client_set_term_offset(
        &mut self,
        term_id: u64,
        offset: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return;
        };
        let prev_offset = rt.display_offset;
        let clamped = offset.min(rt.snapshot.scrollback_count);
        rt.display_offset = clamped;
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        if clamped == 0 {
            rt.latest_scroll_req_id = None;
            rt.scrolled_lines = None;
            rt.scrolled_prompt_marks.clear();
            if prev_offset != 0
                && let Some(conn) = self.multiplexer_clients.connections.get(&host_alias)
            {
                conn.handle.send(ClientMsg::TermScroll {
                    buf_id: remote_buf_id,
                    req_id: 0,
                    display_offset: 0,
                });
            }
            cx.notify();
            return;
        }
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) {
            rt.latest_scroll_req_id = Some(req_id);
        }
        self.multiplexer_clients
            .pending_term_scrolls
            .insert(req_id, term_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermScroll {
                buf_id: remote_buf_id,
                req_id,
                display_offset: clamped,
            });
        }
        cx.notify();
    }

    /// Request a full scrollback search on a remote terminal.
    pub(super) fn multiplexer_client_search_term(
        &mut self,
        term_id: u64,
        query: String,
        case_sensitive: bool,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        self.multiplexer_clients
            .pending_term_searches
            .insert(req_id, term_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermSearch {
                buf_id: remote_buf_id,
                req_id,
                query,
                case_sensitive,
            });
            return true;
        }
        false
    }

    /// Request OSC 133 prompt navigation (`-1`=prev, `+1`=next, `0`=copy output) on a remote terminal.
    pub(super) fn multiplexer_client_prompt_nav_term(
        &mut self,
        term_id: u64,
        direction: i8,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        let current_display_offset = rt.display_offset;
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        self.multiplexer_clients
            .pending_term_prompt_navs
            .insert(req_id, term_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermPromptNav {
                buf_id: remote_buf_id,
                req_id,
                direction,
                current_display_offset,
            });
            return true;
        }
        false
    }

    /// Resolve a link at `(row, col)` on a remote terminal (for hover underline or Cmd+Click).
    pub(super) fn multiplexer_client_resolve_term_link(
        &mut self,
        term_id: u64,
        row: usize,
        col: usize,
        open_on_resolve: bool,
    ) -> bool {
        let purpose = if open_on_resolve {
            RemoteTermLinkPurpose::Open
        } else {
            RemoteTermLinkPurpose::Hover
        };
        self.multiplexer_client_resolve_term_link_with_purpose(term_id, row, col, purpose)
    }

    /// Resolve a link at `(row, col)` on a remote terminal to populate an open
    /// right-click context menu (`seq`) once the host replies.
    pub(super) fn multiplexer_client_resolve_term_link_for_context_menu(
        &mut self,
        term_id: u64,
        row: usize,
        col: usize,
        seq: u64,
    ) -> bool {
        self.multiplexer_client_resolve_term_link_with_purpose(
            term_id,
            row,
            col,
            RemoteTermLinkPurpose::ContextMenu { seq },
        )
    }

    fn multiplexer_client_resolve_term_link_with_purpose(
        &mut self,
        term_id: u64,
        row: usize,
        col: usize,
        purpose: RemoteTermLinkPurpose,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        let display_offset = rt.display_offset;
        if purpose == RemoteTermLinkPurpose::Hover {
            if self.multiplexer_clients.last_hover_link_query
                == Some((term_id, row, col, display_offset))
            {
                return true;
            }
            self.multiplexer_clients.last_hover_link_query =
                Some((term_id, row, col, display_offset));
        } else if purpose == RemoteTermLinkPurpose::Open {
            self.multiplexer_clients.last_hover_link_query =
                Some((term_id, row, col, display_offset));
        }
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        self.multiplexer_clients
            .pending_term_links
            .insert(req_id, (term_id, row, col, purpose));
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermResolveLink {
                buf_id: remote_buf_id,
                req_id,
                row,
                col,
                display_offset,
            });
            return true;
        }
        false
    }

    /// Open a resolved `TermLinkTarget` from a remote terminal (URLs open locally;
    /// `file:line:col` paths open on the remote host via `OpenFile` and jump to line/col).
    pub(super) fn open_remote_term_link_target(
        &mut self,
        host_alias: &str,
        target: crate::terminal::TermLinkTarget,
        cx: &mut Context<Self>,
    ) {
        match target {
            crate::terminal::TermLinkTarget::Url(url) => self.open_terminal_url(&url, cx),
            crate::terminal::TermLinkTarget::File { path, line, col } => {
                let path_str = path.to_string_lossy().into_owned();
                if let Some(l) = line {
                    self.multiplexer_clients
                        .pending_remote_gotos
                        .insert((host_alias.to_string(), path_str.clone()), (l, col));
                }
                self.multiplexer_open_remote_file(host_alias, &path_str, cx);
                // If already open locally, jump immediately.
                if let Some(l) = line
                    && let Some(r) = self.active.remote.as_deref()
                    && r.host_alias == host_alias
                    && self.active.buffer.len() > 0
                {
                    let matches_open = self
                        .multiplexer_clients
                        .connections
                        .get(host_alias)
                        .and_then(|c| {
                            c.remote_buffers
                                .iter()
                                .find(|b| b.buf_id == r.remote_buf_id)
                        })
                        .is_some_and(|b| b.path.as_deref() == Some(path_str.as_str()));
                    if matches_open {
                        self.multiplexer_clients
                            .pending_remote_gotos
                            .remove(&(host_alias.to_string(), path_str));
                        self.goto_line_column((l, col), cx);
                    }
                }
            }
        }
    }

    /// Ask connected remote host `alias` to spawn a new terminal buffer and
    /// automatically switch to it once `BufferAdded` arrives.
    pub(crate) fn multiplexer_spawn_remote_terminal(
        &mut self,
        alias: &str,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let target_alias = if alias.trim().is_empty() {
            if let Some(f) = self.multiplexer_clients.focused_host.clone() {
                f
            } else if let Some(r) = self.active.remote.as_deref() {
                r.host_alias.clone()
            } else if let Some(first) = self
                .multiplexer_clients
                .connections
                .values()
                .find(|c| c.connected)
            {
                first.alias.clone()
            } else {
                self.echo("multiplexer: no connected remote host", cx);
                return;
            }
        } else {
            alias.trim().to_string()
        };
        let Some(conn) = self.multiplexer_clients.connections.get(&target_alias) else {
            self.echo(
                format!("multiplexer: host '{target_alias}' is not connected"),
                cx,
            );
            return;
        };
        if !conn.connected {
            self.echo(
                format!("multiplexer: host '{target_alias}' is not connected"),
                cx,
            );
            return;
        }
        if let Some(s) = conn.session.as_ref()
            && !s.permissions.can_edit
        {
            self.echo(format!("multiplexer: '{target_alias}' is read-only"), cx);
            return;
        }
        let active_remote_buf_id = self
            .active
            .remote
            .as_deref()
            .filter(|r| r.host_alias == target_alias)
            .map(|r| r.remote_buf_id);
        let active_remote_gid = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == target_alias.as_str())
            .map(|(_, gid)| gid);
        let dir = directory
            .filter(|d| !d.trim().is_empty())
            .or_else(|| {
                self.multiplexer_clients
                    .remote_term_for_buffer(&self.active.name)
                    .filter(|rt| rt.host_alias == target_alias)
                    .and_then(|rt| rt.snapshot.cwd.clone())
            })
            .or_else(|| {
                let bid = active_remote_buf_id?;
                conn.remote_buffers
                    .iter()
                    .find(|b| b.buf_id == bid)
                    .and_then(|b| b.path.as_deref())
                    .and_then(|p| Path::new(p).parent())
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .or_else(|| {
                let gid = active_remote_gid?;
                conn.remote_tab_groups
                    .iter()
                    .find(|g| g.id == gid)
                    .and_then(|g| g.directory.clone())
                    .filter(|d| !d.trim().is_empty())
            });
        *self
            .multiplexer_clients
            .pending_spawn_terminals
            .entry(target_alias.clone())
            .or_insert(0) += 1;
        conn.handle.send(ClientMsg::SpawnTerminal {
            name: None,
            directory: dir,
        });
        self.echo(
            format!("multiplexer: opening terminal on {target_alias}…"),
            cx,
        );
    }

    /// Ask connected remote host `alias` to open Magit for the git repository
    /// enclosing `directory` (or the active remote terminal's live OSC 7 CWD /
    /// active remote file's parent directory / host CWD) and switch to
    /// `alias:*magit*` once advertised.
    pub(crate) fn multiplexer_open_remote_magit(
        &mut self,
        alias: &str,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let target_alias = if alias.trim().is_empty() {
            if let Some(r) = self.active.remote.as_deref() {
                r.host_alias.clone()
            } else if let Some(f) = self.multiplexer_clients.focused_host.clone() {
                f
            } else if let Some(first) = self
                .multiplexer_clients
                .connections
                .values()
                .find(|c| c.connected)
            {
                first.alias.clone()
            } else {
                self.echo("multiplexer: no connected remote host", cx);
                return;
            }
        } else {
            alias.trim().to_string()
        };
        let Some(conn) = self.multiplexer_clients.connections.get(&target_alias) else {
            self.echo(
                format!("multiplexer: host '{target_alias}' is not connected"),
                cx,
            );
            return;
        };
        if !conn.connected {
            self.echo(
                format!("multiplexer: host '{target_alias}' is not connected"),
                cx,
            );
            return;
        }
        if let Some(s) = conn.session.as_ref() {
            if !s.permissions.can_open_files {
                self.echo(format!("multiplexer: '{target_alias}' is read-only"), cx);
                return;
            }
            if !s.capabilities.is_empty() && !s.capabilities.iter().any(|c| c == "magit") {
                self.echo(
                    format!("multiplexer: host '{target_alias}' does not support remote magit"),
                    cx,
                );
                return;
            }
        }
        let dir = directory
            .filter(|d| !d.trim().is_empty())
            .or_else(|| {
                self.multiplexer_clients
                    .remote_term_for_buffer(&self.active.name)
                    .filter(|rt| rt.host_alias == target_alias)
                    .and_then(|rt| rt.snapshot.cwd.clone())
            })
            .or_else(|| {
                let r = self.active.remote.as_deref()?;
                if r.host_alias != target_alias {
                    return None;
                }
                let path = conn
                    .remote_buffers
                    .iter()
                    .find(|b| b.buf_id == r.remote_buf_id)
                    .and_then(|b| b.path.as_deref())?;
                std::path::Path::new(path)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                conn.session
                    .as_ref()
                    .map(|s| s.cwd.clone())
                    .filter(|s| !s.is_empty())
            });
        self.multiplexer_clients
            .pending_open_magit
            .insert(target_alias.clone());
        conn.handle.send(ClientMsg::OpenMagit { directory: dir });
        self.echo(format!("multiplexer: opening magit on {target_alias}…"), cx);
    }

    /// Upload in-memory bytes (such as a pasted clipboard image) to a remote
    /// multiplexer host on a background thread and paste the staged host path
    /// into remote terminal `term_id`.
    pub(super) fn multiplexer_client_upload_bytes_and_paste(
        &mut self,
        term_id: u64,
        filename: String,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return;
        };
        if rt.exited {
            self.echo("multiplexer: remote terminal has exited", cx);
            return;
        }
        if bytes.len() > MAX_UPLOAD_BYTES {
            self.echo(
                format!(
                    "multiplexer: clipboard image exceeds {} MiB upload limit",
                    MAX_UPLOAD_BYTES >> 20
                ),
                cx,
            );
            return;
        }
        let host_alias = rt.host_alias.clone();
        let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) else {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return;
        };
        if !conn.connected {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return;
        }
        if let Some(session) = conn.session.as_ref() {
            if !session.permissions.can_edit {
                self.echo(format!("multiplexer: '{host_alias}' is read-only"), cx);
                return;
            }
            if !session.capabilities.is_empty()
                && !session.capabilities.iter().any(|c| c == "uploads")
            {
                self.echo(
                    format!("multiplexer: host '{host_alias}' does not support file uploads"),
                    cx,
                );
                return;
            }
        }
        let handle = conn.handle.clone();
        let tx = self.multiplexer_clients.ensure_drain(cx);
        self.echo(format!("Uploading {filename} to {host_alias}..."), cx);
        std::thread::spawn(move || {
            let (remote_paths, errors) = match handle.upload_file(&filename, &bytes) {
                Ok(resp) => (vec![resp.path], Vec::new()),
                Err(e) => (Vec::new(), vec![format!("'{filename}': {e}")]),
            };
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::TermUploadComplete {
                term_id,
                host_alias,
                remote_paths,
                errors,
                skipped_dirs: 0,
            });
        });
    }

    /// Upload locally dropped files to the remote multiplexer host on a
    /// background thread, then paste the staged host-side path(s) into the
    /// remote terminal `term_id`.
    pub(super) fn multiplexer_client_upload_and_paste_files(
        &mut self,
        term_id: u64,
        files: Vec<PathBuf>,
        skipped_dirs: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return;
        };
        if rt.exited {
            self.echo("multiplexer: remote terminal has exited", cx);
            return;
        }
        let host_alias = rt.host_alias.clone();
        let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) else {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return;
        };
        if !conn.connected {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return;
        }
        if let Some(session) = conn.session.as_ref() {
            if !session.permissions.can_edit {
                self.echo(format!("multiplexer: '{host_alias}' is read-only"), cx);
                return;
            }
            if !session.capabilities.is_empty()
                && !session.capabilities.iter().any(|c| c == "uploads")
            {
                self.echo(
                    format!("multiplexer: host '{host_alias}' does not support file uploads"),
                    cx,
                );
                return;
            }
        }
        let handle = conn.handle.clone();
        let tx = self.multiplexer_clients.ensure_drain(cx);
        let status_msg = if files.len() == 1 {
            let label = files[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| files[0].to_string_lossy().into_owned());
            format!("Uploading {label} to {host_alias}...")
        } else {
            format!("Uploading {} files to {host_alias}...", files.len())
        };
        self.echo(status_msg, cx);

        std::thread::spawn(move || {
            let mut remote_paths = Vec::new();
            let mut errors = Vec::new();
            for path in files {
                let filename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "upload".into());
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() > MAX_UPLOAD_BYTES as u64 => {
                        errors.push(format!(
                            "'{filename}' exceeds {} MiB upload limit",
                            MAX_UPLOAD_BYTES >> 20
                        ));
                        continue;
                    }
                    Err(e) => {
                        errors.push(format!("cannot read '{filename}': {e}"));
                        continue;
                    }
                    Ok(_) => {}
                }
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        errors.push(format!("cannot read '{filename}': {e}"));
                        continue;
                    }
                };
                match handle.upload_file(&filename, &bytes) {
                    Ok(resp) => remote_paths.push(resp.path),
                    Err(e) => errors.push(format!("'{filename}': {e}")),
                }
            }
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::TermUploadComplete {
                term_id,
                host_alias,
                remote_paths,
                errors,
                skipped_dirs,
            });
        });
    }

    /// Upload locally dropped images for a remote multiplexed Writer (`prose-mode`)
    /// buffer on a background thread. Saved host buffers place the image beside the
    /// document (e.g. `assets/shot.png`); unsaved host buffers stage it under the
    /// host's uploads directory for automatic relocation on first save.
    pub(super) fn multiplexer_client_upload_prose_images(
        &mut self,
        remote: RemoteDocHandle,
        files: Vec<PathBuf>,
        anchor: usize,
        cx: &mut Context<Self>,
    ) {
        let host_alias = remote.host_alias;
        let remote_buf_id = remote.remote_buf_id;
        let local_buf_id = self.active.id;
        let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) else {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return;
        };
        if !conn.connected || remote.disconnected {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return;
        }
        let mut supports_prose_images = true;
        if let Some(session) = conn.session.as_ref() {
            if !session.permissions.can_edit {
                self.echo(format!("multiplexer: '{host_alias}' is read-only"), cx);
                return;
            }
            if !session.capabilities.is_empty()
                && !session
                    .capabilities
                    .iter()
                    .any(|c| c == "prose_images" || c == "uploads")
            {
                self.echo(
                    format!("multiplexer: host '{host_alias}' does not support image uploads"),
                    cx,
                );
                return;
            }
            if !session.capabilities.is_empty() {
                supports_prose_images = session.capabilities.iter().any(|c| c == "prose_images");
            }
        }

        let handle = conn.handle.clone();
        let tx = self.multiplexer_clients.ensure_drain(cx);
        let status_msg = if files.len() == 1 {
            let label = files[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| files[0].to_string_lossy().into_owned());
            format!("Uploading {label} to {host_alias}...")
        } else {
            format!("Uploading {} images to {host_alias}...", files.len())
        };
        self.echo(status_msg, cx);

        std::thread::spawn(move || {
            let blob_dir = multiplexer_cache_dir().join("blobs");
            let mut uploaded = Vec::new();
            let mut errors = Vec::new();
            for path in files {
                let filename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "image.png".into());
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() > MAX_UPLOAD_BYTES as u64 => {
                        errors.push(format!(
                            "'{filename}' exceeds {} MiB upload limit",
                            MAX_UPLOAD_BYTES >> 20
                        ));
                        continue;
                    }
                    Err(e) => {
                        errors.push(format!("cannot read '{filename}': {e}"));
                        continue;
                    }
                    Ok(_) => {}
                }
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        errors.push(format!("cannot read '{filename}': {e}"));
                        continue;
                    }
                };
                let res = if supports_prose_images {
                    handle.upload_buffer_image(remote_buf_id, &filename, &bytes)
                } else {
                    handle.upload_file(&filename, &bytes)
                };
                match res {
                    Ok(resp) => {
                        let markdown_src = resp.markdown_src.unwrap_or(resp.path);
                        // Pre-populate the client's local blob cache so the image
                        // renders immediately without waiting for a host blob fetch.
                        let cached_blob_path = if resp.sha256.len() == 64
                            && resp.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            let target =
                                blob_dir.join(format!("{}.png", resp.sha256.to_ascii_lowercase()));
                            if target.exists()
                                || write_bytes_atomic_private(&target, &bytes).is_ok()
                            {
                                Some(target)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        uploaded.push(UploadedProseImage {
                            filename,
                            markdown_src,
                            cached_blob_path,
                            staged: resp.staged,
                        });
                    }
                    Err(e) => errors.push(format!("'{filename}': {e}")),
                }
            }
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::ProseImageUploadComplete {
                local_buf_id,
                host_alias,
                anchor,
                uploaded,
                errors,
            });
        });
    }

    /// Forward terminal viewport resize to a remote terminal (debounced by size).
    pub(super) fn multiplexer_client_send_term_resize(
        &mut self,
        term_id: u64,
        cols: usize,
        rows: usize,
    ) {
        let cols_u16 = cols.clamp(1, u16::MAX as usize) as u16;
        let rows_u16 = rows.clamp(1, u16::MAX as usize) as u16;
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return;
        };
        if rt.last_sent_size == Some((cols_u16, rows_u16)) {
            return;
        }
        rt.last_sent_size = Some((cols_u16, rows_u16));
        let alias = rt.host_alias.clone();
        let buf_id = rt.remote_buf_id;
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::TermResize {
                buf_id,
                cols: cols_u16,
                rows: rows_u16,
            });
        }
    }

    /// Send local cursor/mark presence to the remote host if the active buffer is remote.
    #[allow(dead_code)]
    pub(super) fn multiplexer_client_send_presence(&self) {
        let Some(remote) = self.active.remote.as_deref() else {
            return;
        };
        if let Some(conn) = self.multiplexer_clients.connections.get(&remote.host_alias) {
            let mark = self
                .active
                .mark_active
                .then_some(self.active.selected_range.start);
            conn.handle.send(ClientMsg::Presence {
                buf_id: remote.remote_buf_id,
                cursor: CursorState {
                    point: self.point(),
                    mark,
                },
            });
        }
    }

    /// Clean up remote subscription & terminal state for a killed remote document.
    pub(super) fn multiplexer_client_cleanup_remote(
        &mut self,
        doc_id: BufferId,
        remote: &RemoteDocHandle,
    ) {
        if let Some(conn) = self.multiplexer_clients.connections.get(&remote.host_alias) {
            conn.handle.send(ClientMsg::Unsubscribe {
                buf_id: remote.remote_buf_id,
            });
        }
        let term_id = REMOTE_TERM_ID_BIT | doc_id;
        self.multiplexer_clients.remote_terminals.remove(&term_id);
        self.publish_multiplexer_ui_snapshot();
    }

    /// Clean up remote subscription & terminal state when a remote buffer is killed locally.
    pub(super) fn multiplexer_client_on_buffer_killed(&mut self, doc: &Document) {
        if let Some(remote) = doc.remote.as_deref() {
            let remote = remote.clone();
            self.multiplexer_client_cleanup_remote(doc.id, &remote);
        }
    }

    /// Submit a response to an active remote prompt (`PromptRequest`) if one is open.
    pub(crate) fn multiplexer_client_submit_prompt_response(
        &mut self,
        answer: Option<String>,
        _cx: &mut Context<Self>,
    ) {
        if let Some((alias, prompt_id)) = self.multiplexer_clients.active_remote_prompt.take()
            && let Some(conn) = self.multiplexer_clients.connections.get(&alias)
        {
            conn.handle
                .send(ClientMsg::PromptResponse { prompt_id, answer });
        }
    }

    /// If a remote transient menu is active, dispatch `command` to the host
    /// instead of evaluating it locally. Returns `true` when handled remotely.
    pub(super) fn multiplexer_client_invoke_transient(
        &mut self,
        command: &str,
        sticky: bool,
    ) -> bool {
        let Some((alias, transient_id, remote_buf_id)) = (if sticky {
            self.multiplexer_clients.active_remote_transient.clone()
        } else {
            self.multiplexer_clients.active_remote_transient.take()
        }) else {
            return false;
        };
        let point = self
            .docs()
            .find(|d| {
                d.remote
                    .as_deref()
                    .is_some_and(|r| r.host_alias == alias && r.remote_buf_id == remote_buf_id)
            })
            .map(|d| d.selected_range.end)
            .unwrap_or(0);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::TransientInvoke {
                transient_id,
                buf_id: remote_buf_id,
                command: command.to_string(),
                point,
            });
        }
        true
    }

    /// Dismiss any active remote transient menu, notifying the host.
    pub(super) fn multiplexer_client_dismiss_transient(&mut self) {
        if let Some((alias, transient_id, _)) =
            self.multiplexer_clients.active_remote_transient.take()
            && let Some(conn) = self.multiplexer_clients.connections.get(&alias)
        {
            conn.handle
                .send(ClientMsg::TransientDismiss { transient_id });
        }
    }

    // ── Inbound event dispatcher (GPUI foreground) ──────────────────────────

    fn handle_multiplexer_client_event(
        &mut self,
        ev: MultiplexerClientUiEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            MultiplexerClientUiEvent::PairComplete {
                alias,
                url,
                token,
                pinned_fingerprint,
                host_name,
            } => {
                self.echo(
                    format!("multiplexer: paired with {host_name} as '{alias}'"),
                    cx,
                );
                let token_opt = (!token.is_empty()).then_some(token);
                let auto_focus = self.multiplexer_clients.auto_focus_on_attach;
                let focus_alias = alias.clone();
                self.multiplexer_connect(alias, url, token_opt, pinned_fingerprint, true, cx);
                if auto_focus {
                    self.multiplexer_set_focused_host(Some(focus_alias), cx);
                }
            }
            MultiplexerClientUiEvent::PairFailed { reason } => {
                self.multiplexer_clients.auto_focus_on_attach = false;
                self.echo(format!("multiplexer: pairing failed: {reason}"), cx);
                self.refresh_multiplexer_dashboard(cx);
                cx.notify();
            }
            MultiplexerClientUiEvent::BlobReady { sha256, path } => {
                self.multiplexer_clients.pending_blobs.remove(&sha256);
                self.ensure_remote_image_decoded(path, cx);
                cx.notify();
            }
            MultiplexerClientUiEvent::BlobFailed { sha256 } => {
                self.multiplexer_clients.pending_blobs.remove(&sha256);
            }
            MultiplexerClientUiEvent::TermUploadComplete {
                term_id,
                host_alias,
                remote_paths,
                errors,
                skipped_dirs,
            } => {
                if !remote_paths.is_empty() {
                    let still_running = self
                        .multiplexer_clients
                        .remote_terminals
                        .get(&term_id)
                        .is_some_and(|rt| !rt.exited);
                    if still_running {
                        let formatted = format_terminal_drop_paths(&remote_paths);
                        self.multiplexer_client_send_term_paste(term_id, formatted);
                        let mut msg = if remote_paths.len() == 1 {
                            let name = std::path::Path::new(&remote_paths[0])
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| remote_paths[0].clone());
                            format!("Uploaded {name} to {host_alias}")
                        } else {
                            format!("Uploaded {} files to {host_alias}", remote_paths.len())
                        };
                        if skipped_dirs > 0 {
                            msg.push_str(&format!(
                                " (skipped {skipped_dirs} {})",
                                if skipped_dirs == 1 {
                                    "folder"
                                } else {
                                    "folders"
                                }
                            ));
                        }
                        if !errors.is_empty() {
                            msg.push_str(&format!(" ({} failed: {})", errors.len(), errors[0]));
                        }
                        self.echo(msg, cx);
                    } else {
                        self.echo(
                            format!("Uploaded to {host_alias}, but remote terminal exited"),
                            cx,
                        );
                    }
                    cx.notify();
                } else if !errors.is_empty() {
                    self.echo(format!("multiplexer upload failed: {}", errors[0]), cx);
                }
            }
            MultiplexerClientUiEvent::ProseImageUploadComplete {
                local_buf_id,
                host_alias,
                anchor,
                uploaded,
                errors,
            } => {
                if !uploaded.is_empty() {
                    let mut to_decode = Vec::new();
                    let srcs: Vec<String> =
                        uploaded.iter().map(|u| u.markdown_src.clone()).collect();
                    if let Some(doc) = self.doc_by_id_mut(local_buf_id) {
                        for u in &uploaded {
                            if let Some(blob_path) = u.cached_blob_path.clone() {
                                doc.prose_remote_blobs
                                    .insert(u.markdown_src.clone(), blob_path.clone());
                                to_decode.push(blob_path);
                            }
                        }
                    }
                    for p in to_decode {
                        self.ensure_remote_image_decoded(p, cx);
                    }
                    if self.active.id == local_buf_id && self.is_prose() && !self.active.read_only {
                        self.prose_insert_formatted_images(&srcs, anchor, cx);
                    } else if let Some(target_name) = self
                        .doc_by_id(local_buf_id)
                        .filter(|d| d.prose.is_some() && !d.read_only)
                        .map(|d| d.name.clone())
                    {
                        let prev = self.active.name.clone();
                        self.switch_to_buffer(&target_name, cx);
                        self.prose_insert_formatted_images(&srcs, anchor, cx);
                        self.switch_to_buffer(&prev, cx);
                    }
                    let any_staged = uploaded.iter().any(|u| u.staged);
                    let mut msg = if uploaded.len() == 1 {
                        if uploaded[0].staged {
                            format!(
                                "Uploaded {} to {host_alias} (staged; will move to assets/ on save)",
                                uploaded[0].filename
                            )
                        } else {
                            format!(
                                "Uploaded {} -> {} on {host_alias}",
                                uploaded[0].filename, uploaded[0].markdown_src
                            )
                        }
                    } else if any_staged {
                        format!(
                            "Uploaded {} images to {host_alias} (staged; will move to assets/ on save)",
                            uploaded.len()
                        )
                    } else {
                        format!("Uploaded {} images to {host_alias}", uploaded.len())
                    };
                    if !errors.is_empty() {
                        msg.push_str(&format!(" ({} failed: {})", errors.len(), errors[0]));
                    }
                    self.echo(msg, cx);
                    cx.notify();
                } else if !errors.is_empty() {
                    self.echo(
                        format!("multiplexer image upload failed: {}", errors[0]),
                        cx,
                    );
                }
            }
            MultiplexerClientUiEvent::Client { conn_id, event } => {
                // Ignore stale events from a replaced/closed connection generation!
                let ev_alias = match &event {
                    MultiplexerClientEvent::Connected { alias, .. }
                    | MultiplexerClientEvent::Reconnecting { alias, .. }
                    | MultiplexerClientEvent::Disconnected { alias, .. }
                    | MultiplexerClientEvent::ServerMsg { alias, .. } => alias.as_str(),
                };
                if self
                    .multiplexer_clients
                    .connections
                    .get(ev_alias)
                    .is_none_or(|c| c.conn_id != conn_id)
                {
                    return;
                }
                match event {
                    MultiplexerClientEvent::Connected { alias, session } => {
                        let session_changed = if let Some(conn) =
                            self.multiplexer_clients.connections.get_mut(&alias)
                        {
                            let changed = conn
                                .last_session_id
                                .as_deref()
                                .is_some_and(|prev| prev != session.session_id);
                            conn.last_session_id = Some(session.session_id.clone());
                            conn.connected = true;
                            conn.last_error = None;
                            conn.session = Some(session);
                            changed
                        } else {
                            false
                        };
                        self.mark_host_docs_disconnected(&alias, false);
                        self.resubscribe_open_docs_for(&alias, session_changed);
                        self.echo(format!("multiplexer: connected to {alias}"), cx);
                        self.multiplexer_ui_changed(cx);
                    }
                    MultiplexerClientEvent::Reconnecting {
                        alias,
                        attempt,
                        reason,
                    } => {
                        if let Some(conn) = self.multiplexer_clients.connections.get_mut(&alias) {
                            conn.connected = false;
                            conn.last_error = Some(format!("attempt {attempt}: {reason}"));
                        }
                        self.mark_host_docs_disconnected(&alias, true);
                        self.multiplexer_ui_changed(cx);
                    }
                    MultiplexerClientEvent::Disconnected { alias, reason } => {
                        if let Some(conn) = self.multiplexer_clients.connections.get_mut(&alias) {
                            conn.connected = false;
                            conn.last_error = Some(reason);
                        }
                        self.multiplexer_clients
                            .pending_new_tab_group
                            .remove(&alias);
                        self.multiplexer_clients.pending_split_pane.remove(&alias);
                        if self
                            .multiplexer_clients
                            .active_remote_prompt
                            .as_ref()
                            .is_some_and(|(a, _)| a == &alias)
                        {
                            self.multiplexer_clients.active_remote_prompt = None;
                        }
                        if self
                            .multiplexer_clients
                            .active_remote_transient
                            .as_ref()
                            .is_some_and(|(a, _, _)| a == &alias)
                        {
                            self.multiplexer_clients.active_remote_transient = None;
                            self.transient = None;
                        }
                        if self.multiplexer_clients.focused_host.as_deref() == Some(alias.as_str())
                        {
                            self.multiplexer_clients.auto_focus_on_attach = false;
                        }
                        self.mark_host_docs_disconnected(&alias, true);
                        self.multiplexer_ui_changed(cx);
                    }
                    MultiplexerClientEvent::ServerMsg { alias, msg } => {
                        self.handle_remote_server_msg(&alias, msg, cx);
                    }
                }
            }
        }
    }

    pub(super) fn handle_remote_server_msg(
        &mut self,
        alias: &str,
        msg: ServerMsg,
        cx: &mut Context<Self>,
    ) {
        match msg {
            ServerMsg::BufferList {
                buffers,
                tab_groups,
            } => {
                let auto_attach = self.multiplexer_clients.auto_focus_on_attach
                    && self.multiplexer_clients.focused_host.as_deref() == Some(alias);
                if auto_attach {
                    self.multiplexer_clients.auto_focus_on_attach = false;
                }
                let first_to_open = if auto_attach {
                    buffers
                        .iter()
                        .find(|b| !b.name.starts_with('*'))
                        .or_else(|| buffers.first())
                        .map(|b| b.name.clone())
                } else {
                    None
                };
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.remote_buffers = buffers;
                }
                self.apply_remote_tab_groups_update(alias, tab_groups, cx);
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                if auto_attach {
                    let structured_gid = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .filter(|c| c.has_structured_tab_groups())
                        .and_then(MultiplexerHostConnection::preferred_tab_group_id);
                    let opened_group = structured_gid.is_some_and(|gid| {
                        self.multiplexer_open_remote_tab_group(alias, gid, None, cx)
                    });
                    if !opened_group && let Some(name) = first_to_open {
                        self.multiplexer_open_remote_buffer(alias, &name, cx);
                    }
                }
            }
            ServerMsg::TabGroupsUpdated { tab_groups } => {
                self.apply_remote_tab_groups_update(alias, tab_groups, cx);
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                cx.notify();
            }
            // Desktop Macros clients highlight/theme locally and don't issue mobile
            // command/directory/notification queries; ignore if sent.
            ServerMsg::SyntaxHighlights { .. }
            | ServerMsg::ThemePalette { .. }
            | ServerMsg::TermNotification { .. }
            | ServerMsg::DirectoryListing { .. }
            | ServerMsg::CommandList { .. } => {}
            ServerMsg::BufferAdded { summary } => {
                let mut open_name = {
                    let pending = self.multiplexer_clients.pending_open_files.get_mut(alias);
                    if let Some(list) = pending {
                        let matched_idx = list.iter().position(|want| {
                            summary.path.as_deref() == Some(want.as_str())
                                || summary.name == *want
                                || want
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .is_some_and(|base| base == summary.name)
                        });
                        if let Some(idx) = matched_idx {
                            list.remove(idx);
                            Some(summary.name.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if open_name.is_none()
                    && summary.kind == BufferKind::Terminal
                    && let Some(cnt) = self
                        .multiplexer_clients
                        .pending_spawn_terminals
                        .get_mut(alias)
                    && *cnt > 0
                {
                    *cnt -= 1;
                    open_name = Some(summary.name.clone());
                }
                let mut force_resubscribe_buf_id: Option<BufferId> = None;
                if open_name.is_none()
                    && summary.name == "*magit*"
                    && self.multiplexer_clients.pending_open_magit.remove(alias)
                {
                    let full_name = remote_buffer_name(alias, &summary.name);
                    let already_open = self.active.name == full_name
                        || self.inactive.iter().any(|d| d.name == full_name);
                    if already_open {
                        for doc in self.docs_mut() {
                            if doc.name == full_name
                                && let Some(r) = doc.remote.as_deref_mut()
                            {
                                r.remote_buf_id = summary.buf_id;
                                r.rev = summary.rev;
                                r.disconnected = false;
                            }
                        }
                        force_resubscribe_buf_id = Some(summary.buf_id);
                    }
                    open_name = Some(summary.name.clone());
                }
                let added_buf_id = summary.buf_id;
                let added_full_name = remote_buffer_name(alias, &summary.name);
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.remote_buffers.retain(|b| b.buf_id != summary.buf_id);
                    conn.remote_buffers.push(summary);
                }
                // If the active remote tab group references this newly announced
                // buffer but wasn't showing it yet (e.g. `TabGroupsUpdated` raced
                // ahead of `BufferAdded`), refresh its layout now.
                if let Some((active_alias, active_gid)) = self
                    .active_remote_tab_group()
                    .map(|(a, g)| (a.to_string(), g))
                    && active_alias == alias
                    && !self.panes.iter().any(|p| p.buffer == added_full_name)
                    && self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .and_then(|c| c.remote_tab_groups.iter().find(|g| g.id == active_gid))
                        .is_some_and(|g| g.layout.find_buffer_pane(added_buf_id).is_some())
                {
                    self.multiplexer_open_remote_tab_group(alias, active_gid, None, cx);
                }
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                if let Some(name) = open_name {
                    self.multiplexer_open_remote_buffer(alias, &name, cx);
                }
                if let Some(buf_id) = force_resubscribe_buf_id
                    && let Some(conn) = self.multiplexer_clients.connections.get(alias)
                {
                    conn.handle.send(ClientMsg::Subscribe {
                        buf_id,
                        last_seen_rev: None,
                        viewport: None,
                    });
                }
            }
            ServerMsg::BufferRemoved { buf_id } => {
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.remote_buffers.retain(|b| b.buf_id != buf_id);
                }
                if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                    && let Some(r) = doc.remote.as_deref_mut()
                {
                    r.disconnected = true;
                    r.remote_peers.clear();
                }
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
            }
            ServerMsg::BufferUpdated { summary } => {
                let full_new = remote_buffer_name(alias, &summary.name);
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    if let Some(b) = conn
                        .remote_buffers
                        .iter_mut()
                        .find(|b| b.buf_id == summary.buf_id)
                    {
                        *b = summary.clone();
                    } else {
                        conn.remote_buffers.push(summary.clone());
                    }
                }
                let renamed = if let Some(doc) = self.remote_doc_mut(alias, summary.buf_id) {
                    let old_name = std::mem::replace(&mut doc.name, full_new.clone());
                    doc.modified = summary.modified;
                    doc.read_only = summary.read_only || summary.kind == BufferKind::Special;
                    if summary.kind == BufferKind::Text {
                        sync_remote_prose_mode(doc, &summary.major_mode);
                    }
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.remote_name = summary.name;
                    }
                    (old_name != full_new).then_some(old_name)
                } else {
                    None
                };
                if let Some(old_name) = renamed {
                    self.rename_pane_buffers(&old_name, &full_new);
                    for rt in self.multiplexer_clients.remote_terminals.values_mut() {
                        if rt.buffer_name == old_name {
                            rt.buffer_name = full_new.clone();
                        }
                    }
                }
                self.publish_multiplexer_ui_snapshot();
                cx.notify();
            }
            ServerMsg::TextSnapshot {
                buf_id,
                rev,
                text,
                meta,
                decorations,
            } => {
                let is_active = self.is_remote_doc_active(alias, buf_id);
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.suppress_send = true;
                        r.rev = rev;
                        r.inflight = None;
                        r.pending.clear();
                        r.disconnected = false;
                    }
                    let old_len = doc.buffer.len();
                    doc.buffer.replace(0..old_len, &text);
                    doc.reset_undo();
                    let clamped = doc.selected_range.end.min(doc.buffer.len());
                    doc.selected_range = clamped..clamped;
                    doc.modified = meta.modified;
                    doc.read_only = meta.read_only || meta.special_mode.is_some();
                    doc.special = meta.special_mode.clone();
                    if meta.special_mode.is_none() && doc.highlighter.is_none() {
                        let hint = meta.path.as_deref().unwrap_or(&meta.name);
                        attach_remote_language(doc, hint);
                    } else if let Some(h) = doc.highlighter.as_mut() {
                        h.set_text(doc.buffer.rope());
                    }
                    if meta.special_mode.is_none() {
                        sync_remote_prose_mode(doc, &meta.major_mode);
                    }
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.suppress_send = false;
                    }
                }
                self.apply_remote_decorations(alias, buf_id, *decorations, cx);
                if is_active {
                    self.lines.clear();
                    if let Some(path) = meta.path.as_deref()
                        && let Some(goto) = self
                            .multiplexer_clients
                            .pending_remote_gotos
                            .remove(&(alias.to_string(), path.to_string()))
                    {
                        self.goto_line_column(goto, cx);
                    }
                }
                cx.notify();
            }
            ServerMsg::Welcome { client_id, .. } => {
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.client_id = client_id;
                }
            }
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client,
                ack_client_op,
                edits,
            } => {
                let my_client_id = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .map(|c| c.client_id)
                    .unwrap_or(1);
                let is_active = self.is_remote_doc_active(alias, buf_id);
                let mut flush_pending: Option<Vec<ByteEdit>> = None;
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    let to_apply: Vec<ByteEdit> = if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                        if origin_client == my_client_id
                            && let Some(ack_id) = ack_client_op
                            && r.inflight.as_ref().is_some_and(|(id, _)| *id == ack_id)
                        {
                            // Our single in-flight edit was acknowledged by the host!
                            r.inflight = None;
                            if !r.pending.is_empty() {
                                flush_pending = Some(std::mem::take(&mut r.pending));
                            }
                            Vec::new()
                        } else {
                            // Transform incoming edits against in-flight then queued pending edits
                            // using our assigned `client_id` & `origin_client` for exact Jupiter OT!
                            let mut incoming = edits;
                            if let Some((_, local_edits)) = r.inflight.as_mut() {
                                let (next_local, next_inc) = transform_batch(
                                    local_edits,
                                    &incoming,
                                    my_client_id,
                                    origin_client,
                                );
                                *local_edits = next_local;
                                incoming = next_inc;
                            }
                            if !r.pending.is_empty() {
                                let (next_pending, next_inc) = transform_batch(
                                    &r.pending,
                                    &incoming,
                                    my_client_id,
                                    origin_client,
                                );
                                r.pending = next_pending;
                                incoming = next_inc;
                            }
                            incoming
                        }
                    } else {
                        edits
                    };

                    if !to_apply.is_empty() {
                        if let Some(r) = doc.remote.as_deref_mut() {
                            r.suppress_send = true;
                        }
                        let mut pt = doc.selected_range.end;
                        for edit in &to_apply {
                            let len = doc.buffer.len();
                            let start = doc.buffer.snap(edit.start.min(len));
                            let end = doc.buffer.snap(edit.end.min(len)).max(start);
                            let positions = doc.highlighter.is_some().then(|| {
                                (
                                    start,
                                    end,
                                    doc.buffer.point_at(start),
                                    doc.buffer.point_at(end),
                                )
                            });
                            let removed_newlines = doc.buffer.line_index_at_byte(end)
                                - doc.buffer.line_index_at_byte(start);
                            doc.buffer.replace(start..end, &edit.text);
                            let line_delta = edit.text.matches('\n').count() as isize
                                - removed_newlines as isize;
                            let start_line = doc.buffer.byte_to_position(start).0;
                            doc.overlays.adjust_for_edit(
                                start,
                                end,
                                edit.text.len(),
                                line_delta,
                                start_line,
                                false,
                            );
                            if let Some((start_byte, old_end_byte, start_point, old_end_point)) =
                                positions
                            {
                                let new_end_byte = start_byte + edit.text.len();
                                let new_end_point = doc.buffer.point_at(new_end_byte);
                                if let Some(h) = doc.highlighter.as_mut() {
                                    h.apply_edit(&highlights::highlight::Edit {
                                        start_byte,
                                        old_end_byte,
                                        new_end_byte,
                                        start_point,
                                        old_end_point,
                                        new_end_point,
                                    });
                                    h.reparse(doc.buffer.rope());
                                }
                            }
                            pt = transform_pos(pt, edit, true).min(doc.buffer.len());
                        }
                        doc.selected_range = pt..pt;
                        if let Some(r) = doc.remote.as_deref_mut() {
                            r.suppress_send = false;
                        }
                    }
                }
                if let Some(pending_edits) = flush_pending {
                    let next_op_id = self.multiplexer_clients.alloc_op_id();
                    if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                        && let Some(r) = doc.remote.as_deref_mut()
                    {
                        r.inflight = Some((next_op_id, pending_edits.clone()));
                    }
                    if let Some(conn) = self.multiplexer_clients.connections.get(alias) {
                        conn.handle.send(ClientMsg::TextEdit {
                            buf_id,
                            base_rev: rev,
                            client_op_id: next_op_id,
                            edits: pending_edits,
                        });
                    }
                } else {
                    let all_acked = self
                        .remote_doc_mut(alias, buf_id)
                        .and_then(|d| d.remote.as_deref())
                        .is_some_and(|r| r.inflight.is_none() && r.pending.is_empty());
                    if all_acked
                        && let Some(path) = self
                            .multiplexer_clients
                            .pending_save_as
                            .remove(&(alias.to_string(), buf_id))
                        && let Some(conn) = self.multiplexer_clients.connections.get(alias)
                    {
                        conn.handle.send(ClientMsg::SaveBufferAs { buf_id, path });
                    }
                }
                if is_active {
                    self.lines.clear();
                }
                cx.notify();
            }
            ServerMsg::DecorationsDelta {
                buf_id,
                rev,
                decorations,
            } => {
                if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                    && let Some(r) = doc.remote.as_deref_mut()
                {
                    r.rev = rev;
                }
                self.apply_remote_decorations(alias, buf_id, *decorations, cx);
                cx.notify();
            }
            ServerMsg::TermSnapshot {
                buf_id,
                rev,
                snapshot,
            } => {
                let images_to_fetch = snapshot.images.clone();
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    let doc_id = doc.id;
                    let name = doc.name.clone();
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                        r.disconnected = false;
                    }
                    let term_id = REMOTE_TERM_ID_BIT | doc_id;
                    self.multiplexer_clients.remote_terminals.insert(
                        term_id,
                        RemoteTerminalState::new(
                            term_id,
                            name,
                            alias.to_string(),
                            buf_id,
                            snapshot,
                        ),
                    );
                }
                self.fetch_remote_term_images(alias, &images_to_fetch, cx);
                self.publish_multiplexer_ui_snapshot();
                cx.notify();
            }
            ServerMsg::TermOutput {
                buf_id,
                rev,
                title,
                exited,
                delta,
            } => {
                let doc_id = self.remote_doc_mut(alias, buf_id).map(|doc| {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                    }
                    doc.id
                });
                let mut images_to_fetch = Vec::new();
                let mut cwd_changed = false;
                let mut newly_exited_name: Option<String> = None;
                if let Some(doc_id) = doc_id {
                    let term_id = REMOTE_TERM_ID_BIT | doc_id;
                    if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) {
                        rt.snapshot.cols = delta.cols;
                        rt.snapshot.rows = delta.rows;
                        rt.snapshot.lines.retain(|r| r.row < delta.rows as usize);
                        for row_data in delta.dirty_rows {
                            let row_idx = row_data.row;
                            if row_idx >= delta.rows as usize {
                                continue;
                            }
                            if let Some(existing) =
                                rt.snapshot.lines.iter_mut().find(|r| r.row == row_idx)
                            {
                                *existing = row_data;
                            } else {
                                rt.snapshot.lines.push(row_data);
                            }
                        }
                        let old_sb = rt.snapshot.scrollback_count;
                        rt.snapshot.cursor_col = delta.cursor_col;
                        rt.snapshot.cursor_row = delta.cursor_row;
                        rt.snapshot.cursor_visible = delta.cursor_visible;
                        rt.snapshot.cursor_shape = delta.cursor_shape;
                        rt.snapshot.modes = delta.modes;
                        rt.snapshot.scrollback_count = delta.scrollback_count;
                        if delta.modes.alternate_screen {
                            rt.display_offset = 0;
                            rt.latest_scroll_req_id = None;
                            rt.scrolled_lines = None;
                            rt.scrolled_prompt_marks.clear();
                        } else if rt.display_offset > 0 {
                            if delta.scrollback_count == 0 {
                                rt.display_offset = 0;
                                rt.latest_scroll_req_id = None;
                                rt.scrolled_lines = None;
                                rt.scrolled_prompt_marks.clear();
                            } else if delta.scrollback_count > old_sb {
                                rt.display_offset = rt
                                    .display_offset
                                    .saturating_add(delta.scrollback_count - old_sb)
                                    .min(delta.scrollback_count);
                            } else if rt.display_offset > delta.scrollback_count {
                                rt.display_offset = delta.scrollback_count;
                            }
                        }
                        if delta.cwd.is_some() && delta.cwd != rt.snapshot.cwd {
                            rt.snapshot.cwd = delta.cwd;
                            cwd_changed = true;
                        }
                        if let Some(marks) = delta.prompt_marks {
                            rt.snapshot.prompt_marks = marks;
                        }
                        if let Some(imgs) = delta.images {
                            images_to_fetch = imgs.clone();
                            rt.snapshot.images = imgs;
                        }
                        if let Some(t) = title {
                            rt.title = t;
                        }
                        if exited && !rt.exited {
                            rt.exited = true;
                            newly_exited_name = Some(rt.buffer_name.clone());
                        }
                    }
                }
                if !images_to_fetch.is_empty() {
                    self.fetch_remote_term_images(alias, &images_to_fetch, cx);
                }
                if cwd_changed {
                    self.publish_multiplexer_ui_snapshot();
                }
                if let Some(name) = newly_exited_name {
                    self.echo(format!("Terminal {name} exited"), cx);
                    self.run_hook_arg("terminal-exit-hook", &name);
                }
                cx.notify();
            }
            ServerMsg::TermClipboard {
                buf_id: _,
                selection,
                text,
            } => {
                let policy = crate::terminal::parse_clipboard_policy(
                    cx.global::<crate::settings::Settings>()
                        .terminal_clipboard_policy(),
                );
                if policy != rustty::ClipboardPolicy::Deny
                    && (selection.is_empty() || selection.contains('c'))
                    && text.len() <= 4 * 1024 * 1024
                {
                    self.set_clipboard(&text, cx);
                }
            }
            ServerMsg::TermScrollbackPage {
                buf_id: _,
                req_id,
                display_offset,
                scrollback_count,
                lines,
                prompt_marks,
            } => {
                if let Some(term_id) = self
                    .multiplexer_clients
                    .pending_term_scrolls
                    .remove(&req_id)
                    && let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id)
                {
                    rt.snapshot.scrollback_count =
                        rt.snapshot.scrollback_count.max(scrollback_count);
                    let matches_req = match rt.latest_scroll_req_id {
                        Some(latest) => latest == req_id,
                        None => rt.display_offset == display_offset,
                    };
                    if matches_req {
                        if display_offset == 0 {
                            rt.display_offset = 0;
                            rt.scrolled_lines = None;
                            rt.scrolled_prompt_marks.clear();
                        } else {
                            let growth = rt
                                .snapshot
                                .scrollback_count
                                .saturating_sub(scrollback_count);
                            rt.display_offset = display_offset
                                .saturating_add(growth)
                                .min(rt.snapshot.scrollback_count);
                            rt.scrolled_lines = Some(lines);
                            rt.scrolled_prompt_marks = prompt_marks;
                        }
                    }
                    cx.notify();
                }
            }
            ServerMsg::TermSearchResults {
                buf_id: _,
                req_id,
                scrollback_count,
                matches,
            } => {
                if let Some(term_id) = self
                    .multiplexer_clients
                    .pending_term_searches
                    .remove(&req_id)
                {
                    if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) {
                        rt.snapshot.scrollback_count = scrollback_count;
                    }
                    if let Some(st) = self.terminal_search.as_mut()
                        && st.term_id == term_id
                    {
                        st.matches = matches
                            .into_iter()
                            .map(|m| rustty::SearchMatch {
                                line: m.line,
                                start_col: m.start_col,
                                length: m.length,
                            })
                            .collect();
                        if st.matches.is_empty() {
                            st.current = None;
                            if let Some(mb) = self.minibuffer.as_mut() {
                                mb.message = "[No matches]".into();
                            }
                        } else {
                            let idx = st.matches.len() - 1;
                            st.current = Some(idx);
                            let target_line = st.matches[idx].line;
                            let target_off = scrollback_count.saturating_sub(target_line);
                            if let Some(mb) = self.minibuffer.as_mut() {
                                mb.message = format!("[{}/{}]", idx + 1, st.matches.len());
                            }
                            self.multiplexer_client_set_term_offset(term_id, target_off, cx);
                        }
                        cx.notify();
                    }
                }
            }
            ServerMsg::TermPromptNavResult {
                buf_id: _,
                req_id,
                display_offset,
                output,
                message,
            } => {
                if let Some(term_id) = self
                    .multiplexer_clients
                    .pending_term_prompt_navs
                    .remove(&req_id)
                {
                    if let Some(off) = display_offset {
                        self.multiplexer_client_set_term_offset(term_id, off, cx);
                    } else if let Some(text) = output {
                        let lines = text.lines().count();
                        self.set_clipboard(&text, cx);
                        self.echo(format!("Copied last command output ({lines} lines)"), cx);
                    } else if let Some(msg) = message {
                        self.echo(msg, cx);
                    }
                }
            }
            ServerMsg::TermLinkResolved {
                buf_id: _,
                req_id,
                row,
                start_col,
                end_col,
                target,
            } => {
                if let Some((term_id, _qrow, _qcol, purpose)) =
                    self.multiplexer_clients.pending_term_links.remove(&req_id)
                {
                    match (purpose, target) {
                        (RemoteTermLinkPurpose::Open, Some(wire_target)) => {
                            let term_target = term_target_from_wire_link(wire_target);
                            self.open_remote_term_link_target(alias, term_target, cx);
                        }
                        (RemoteTermLinkPurpose::ContextMenu { seq }, Some(wire_target)) => {
                            let term_target = term_target_from_wire_link(wire_target);
                            self.context_menu_set_terminal_link(
                                seq,
                                alias.to_string(),
                                term_target,
                                cx,
                            );
                        }
                        (RemoteTermLinkPurpose::Hover, Some(wire_target)) => {
                            let term_target = term_target_from_wire_link(wire_target);
                            let label = match &term_target {
                                crate::terminal::TermLinkTarget::Url(u) => {
                                    format!("Open URL: {u}")
                                }
                                crate::terminal::TermLinkTarget::File { path, line, col } => {
                                    match (line, col) {
                                        (Some(l), Some(c)) => {
                                            format!("Open {alias}:{}:{l}:{c}", path.display())
                                        }
                                        (Some(l), None) => {
                                            format!("Open {alias}:{}:{l}", path.display())
                                        }
                                        _ => format!("Open {alias}:{}", path.display()),
                                    }
                                }
                            };
                            self.terminal_hover = Some(terminal::TerminalHoverLink {
                                term_id,
                                row,
                                start_col,
                                end_col,
                                target: term_target,
                            });
                            self.echo(label, cx);
                            cx.notify();
                        }
                        (RemoteTermLinkPurpose::Hover, None) => {
                            if self
                                .terminal_hover
                                .as_ref()
                                .is_some_and(|h| h.term_id == term_id)
                            {
                                self.terminal_hover = None;
                                cx.notify();
                            }
                        }
                        (
                            RemoteTermLinkPurpose::Open | RemoteTermLinkPurpose::ContextMenu { .. },
                            None,
                        ) => {}
                    }
                }
            }
            ServerMsg::GridSnapshot {
                buf_id,
                rev,
                meta,
                window,
            } => {
                self.apply_remote_grid_snapshot(alias, buf_id, rev, meta, window);
                cx.notify();
            }
            ServerMsg::GridDelta {
                buf_id,
                rev,
                origin_client: _,
                ack_client_op: _,
                delta,
            } => {
                self.apply_remote_grid_delta(alias, buf_id, rev, delta);
                cx.notify();
            }
            ServerMsg::HexSnapshot {
                buf_id,
                rev,
                byte_len,
                page_offset,
                bytes_b64,
            } => {
                let bytes = B64.decode(&bytes_b64).unwrap_or_default();
                let alloc_len = byte_len.min(crate::multiplexer::MAX_EDIT_BYTES);
                let mut full = vec![0u8; alloc_len];
                let end = page_offset.saturating_add(bytes.len()).min(alloc_len);
                if page_offset < end {
                    full[page_offset..end].copy_from_slice(&bytes[..end - page_offset]);
                }
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                        r.disconnected = false;
                    }
                    doc.hex = Some(Box::new(hexbuf::HexDoc::new(full)));
                }
                cx.notify();
            }
            ServerMsg::HexDelta {
                buf_id,
                rev,
                origin_client: _,
                ack_client_op: _,
                op,
                new_len: _,
            } => {
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                    }
                    if let Some(hex) = doc.hex.as_deref_mut() {
                        match op {
                            HexMutation::Overwrite { offset, bytes_b64 } => {
                                let bytes = B64.decode(&bytes_b64).unwrap_or_default();
                                let start = offset.min(hex.data.len());
                                let remove = bytes.len().min(hex.data.len().saturating_sub(start));
                                hex.data.splice(start, remove, &bytes, start);
                            }
                            HexMutation::Insert { offset, bytes_b64 } => {
                                let bytes = B64.decode(&bytes_b64).unwrap_or_default();
                                let start = offset.min(hex.data.len());
                                hex.data.splice(start, 0, &bytes, start);
                            }
                            HexMutation::Delete { offset, len } => {
                                let start = offset.min(hex.data.len());
                                let remove = len.min(hex.data.len().saturating_sub(start));
                                hex.data.splice(start, remove, &[], start);
                            }
                        }
                        doc.modified = true;
                    }
                }
                cx.notify();
            }
            ServerMsg::PresenceUpdate { buf_id, peers } => {
                let my_client_id = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .map(|c| c.client_id);
                if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                    && let Some(r) = doc.remote.as_deref_mut()
                {
                    r.remote_peers = peers
                        .into_iter()
                        .filter(|p| Some(p.client_id) != my_client_id)
                        .collect();
                }
                cx.notify();
            }
            ServerMsg::PromptRequest {
                prompt_id,
                buf_id: _,
                kind,
                prompt,
                initial,
                candidates,
            } => {
                // Open the minibuffer/Helm FIRST so its stale-prompt cleanup cancels
                // any prior prompt rather than the new one we are about to record.
                match kind {
                    PromptKind::Confirm => {
                        self.open_minibuffer(
                            &prompt,
                            MinibufferPurpose::SchemeYesNo("multiplexer--prompt-answer".into()),
                            initial.as_deref().unwrap_or(""),
                            cx,
                        );
                    }
                    PromptKind::Choice if !candidates.is_empty() => {
                        let source_name = prompt.trim_end_matches(": ").trim().to_string();
                        let source = HelmSource {
                            name: if source_name.is_empty() {
                                "Choose".into()
                            } else {
                                source_name
                            },
                            candidates,
                            annotations: HashMap::new(),
                            dynamic: None,
                            raw: false,
                            action: HelmAction::Scheme(vec![(
                                "Select".into(),
                                "multiplexer--prompt-answer".into(),
                            )]),
                            preview: None,
                            tab_group_id: None,
                        };
                        self.helm_open(prompt, vec![source], initial.unwrap_or_default(), cx);
                    }
                    PromptKind::Minibuffer | PromptKind::Choice => {
                        self.open_minibuffer(
                            &prompt,
                            MinibufferPurpose::SchemeCallback("multiplexer--prompt-answer".into()),
                            initial.as_deref().unwrap_or(""),
                            cx,
                        );
                    }
                }
                self.multiplexer_clients.active_remote_prompt =
                    Some((alias.to_string(), prompt_id));
                cx.notify();
            }
            ServerMsg::Echo { message } => {
                self.echo(message, cx);
                cx.notify();
            }
            ServerMsg::TransientOpen {
                transient_id,
                buf_id,
                title,
                sticky,
                columns,
            } => {
                if self
                    .multiplexer_clients
                    .active_remote_transient
                    .as_ref()
                    .is_some_and(|(a, _, _)| a != alias)
                {
                    self.multiplexer_client_dismiss_transient();
                }
                let script_columns: Vec<crate::script::TransientColumn> = columns
                    .into_iter()
                    .map(|col| crate::script::TransientColumn {
                        title: col.title,
                        rows: col
                            .rows
                            .into_iter()
                            .map(|r| crate::script::TransientItem {
                                key: r.key,
                                label: r.label,
                                command: r.command,
                            })
                            .collect(),
                    })
                    .collect();
                self.multiplexer_clients.active_remote_transient =
                    Some((alias.to_string(), transient_id, buf_id));
                self.open_transient(title, script_columns, sticky, cx);
            }
            ServerMsg::TransientClose { transient_id } => {
                if self
                    .multiplexer_clients
                    .active_remote_transient
                    .as_ref()
                    .is_some_and(|(a, id, _)| a == alias && *id == transient_id)
                {
                    self.multiplexer_clients.active_remote_transient = None;
                    self.transient_quit(cx);
                }
            }
            ServerMsg::HostShuttingDown { reason } => {
                self.echo(
                    format!("multiplexer({alias}): host shutting down ({reason})"),
                    cx,
                );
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
                self.mark_host_docs_disconnected(alias, true);
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                cx.notify();
            }
            ServerMsg::Error {
                code,
                message,
                client_op_id,
            } => {
                self.multiplexer_clients.pending_open_magit.remove(alias);
                if let Some(op_id) = client_op_id {
                    // Roll back rejected optimistic edit by clearing inflight/pending
                    // and requesting a clean snapshot from the host!
                    let mut to_resync = Vec::new();
                    for doc in self.docs_mut() {
                        if let Some(r) = doc.remote.as_deref_mut()
                            && r.host_alias == alias
                            && r.inflight.as_ref().is_some_and(|(id, _)| *id == op_id)
                        {
                            r.inflight = None;
                            r.pending.clear();
                            to_resync.push(r.remote_buf_id);
                        }
                    }
                    if let Some(conn) = self.multiplexer_clients.connections.get(alias) {
                        for buf_id in to_resync {
                            conn.handle.send(ClientMsg::Subscribe {
                                buf_id,
                                last_seen_rev: None,
                                viewport: None,
                            });
                        }
                    }
                } else if code == ErrorCode::ResyncRequired {
                    self.resubscribe_open_docs_for(alias, true);
                }
                self.echo(format!("multiplexer({alias}): {message}"), cx);
                cx.notify();
            }
            ServerMsg::Pong { .. }
            | ServerMsg::PathCompletions { .. }
            | ServerMsg::SearchResults { .. }
            | ServerMsg::LspResponse { .. } => {}
        }
    }

    // ── Decoration, Grid, and Blob application helpers ──────────────────────

    fn apply_remote_decorations(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        dec: DecorationState,
        cx: &mut Context<Self>,
    ) {
        let blob_dir = multiplexer_cache_dir().join("blobs");
        let _ = std::fs::create_dir_all(&blob_dir);

        let host_has_prose_images = self
            .multiplexer_clients
            .connections
            .get(alias)
            .and_then(|c| c.session.as_ref())
            .is_none_or(|s| {
                s.capabilities.is_empty() || s.capabilities.iter().any(|c| c == "prose_images")
            });
        let mut to_fetch: Vec<String> = Vec::new();
        let mut to_decode: Vec<PathBuf> = Vec::new();
        if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
            doc.line_faces = dec
                .line_faces
                .into_iter()
                .map(|(l, f)| (l, SharedString::from(f)))
                .collect();
            doc.line_icons = dec
                .line_icons
                .into_iter()
                .map(|(l, icons)| {
                    (
                        l,
                        icons
                            .into_iter()
                            .map(|(col, asset, tint)| {
                                (col, SharedString::from(asset), tint.map(SharedString::from))
                            })
                            .collect(),
                    )
                })
                .collect();
            doc.gutter_dots = dec
                .gutter_dots
                .into_iter()
                .map(|(l, f)| (l, SharedString::from(f)))
                .collect();
            doc.diff_marks = dec
                .diff_marks
                .into_iter()
                .filter_map(|(l, s)| {
                    let m = match s.as_str() {
                        "added" => DiffMark::Added,
                        "modified" => DiffMark::Modified,
                        "removed" => DiffMark::Removed,
                        _ => return None,
                    };
                    Some((l, m))
                })
                .collect();
            doc.overlays.faces = dec
                .overlay_faces
                .into_iter()
                .map(|(s, e, f)| (s..e, SharedString::from(f)))
                .collect();
            doc.overlays.hidden = dec.hidden_ranges.into_iter().map(|(s, e)| s..e).collect();
            doc.overlays.folds = dec.folds.into_iter().map(|(s, e)| s..e).collect();
            doc.overlays.suffixes = dec
                .suffixes
                .into_iter()
                .map(|(l, (t, f))| (l, (SharedString::from(t), SharedString::from(f))))
                .collect();
            doc.overlays.indents = dec.indents;
            doc.overlays.scales = dec.scales;
            doc.overlays.fold_markers = dec.fold_markers;
            doc.overlays.wrap_rev = doc.overlays.wrap_rev.wrapping_add(1);
            doc.line_images.clear();
            for img in dec.line_images {
                if img.sha256.len() != 64 || !img.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                let sha = img.sha256.to_ascii_lowercase();
                let cached = blob_dir.join(format!("{sha}.png"));
                if cached.exists() {
                    to_decode.push(cached.clone());
                    doc.line_images.insert(img.line, (cached, img.width));
                } else {
                    doc.line_images.insert(img.line, (cached, img.width));
                    to_fetch.push(sha);
                }
            }
            if host_has_prose_images {
                doc.prose_remote_blobs.clear();
            }
            for (src, raw_sha) in dec.prose_images {
                if raw_sha.len() != 64 || !raw_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                let sha = raw_sha.to_ascii_lowercase();
                let cached = blob_dir.join(format!("{sha}.png"));
                if cached.exists() {
                    to_decode.push(cached.clone());
                } else {
                    to_fetch.push(sha);
                }
                doc.prose_remote_blobs.insert(src, cached);
            }
        }
        for path in to_decode {
            self.ensure_remote_image_decoded(path, cx);
        }

        if !to_fetch.is_empty()
            && let Some(conn) = self.multiplexer_clients.connections.get(alias)
        {
            let handle = conn.handle.clone();
            let tx = self.multiplexer_clients.ensure_drain(cx);
            for sha in to_fetch {
                if !self.multiplexer_clients.pending_blobs.insert(sha.clone()) {
                    continue;
                }
                let h = handle.clone();
                let tx_c = tx.clone();
                let target = blob_dir.join(format!("{sha}.png"));
                std::thread::spawn(move || {
                    match h
                        .fetch_blob(&sha)
                        .and_then(|bytes| write_bytes_atomic_private(&target, &bytes))
                    {
                        Ok(()) => {
                            let _ = tx_c.unbounded_send(MultiplexerClientUiEvent::BlobReady {
                                sha256: sha,
                                path: target,
                            });
                        }
                        Err(_) => {
                            let _ = tx_c.unbounded_send(MultiplexerClientUiEvent::BlobFailed {
                                sha256: sha,
                            });
                        }
                    }
                });
            }
        }
    }

    fn ensure_remote_image_decoded(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.image_cache.contains_key(&path) {
            return;
        }
        let decode_path = path.clone();
        let decode = cx
            .background_executor()
            .spawn(async move { load_inline_image(&decode_path) });
        cx.spawn(async move |this, cx| {
            let decoded = decode.await;
            this.update(cx, |editor, cx| {
                if let Some(img) = decoded {
                    editor.image_cache.insert(path, img);
                    editor.ensure_cursor_visible();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Fetch and decode any Kitty Graphics images referenced by a remote
    /// terminal snapshot via `GET /v1/blobs/{sha256}`.
    fn fetch_remote_term_images(
        &mut self,
        alias: &str,
        images: &[WireTermImagePlacement],
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        let blob_dir = multiplexer_cache_dir().join("blobs");
        let mut to_fetch = Vec::new();
        let mut to_decode = Vec::new();
        for img in images {
            if img.sha256.len() != 64 || !img.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let sha = img.sha256.to_ascii_lowercase();
            let cached = blob_dir.join(format!("{sha}.png"));
            if cached.exists() {
                to_decode.push(cached);
            } else {
                to_fetch.push(sha);
            }
        }
        for path in to_decode {
            self.ensure_remote_image_decoded(path, cx);
        }
        if !to_fetch.is_empty()
            && let Some(conn) = self.multiplexer_clients.connections.get(alias)
        {
            let handle = conn.handle.clone();
            let tx = self.multiplexer_clients.ensure_drain(cx);
            for sha in to_fetch {
                if !self.multiplexer_clients.pending_blobs.insert(sha.clone()) {
                    continue;
                }
                let h = handle.clone();
                let tx_c = tx.clone();
                let target = blob_dir.join(format!("{sha}.png"));
                std::thread::spawn(move || {
                    match h
                        .fetch_blob(&sha)
                        .and_then(|bytes| write_bytes_atomic_private(&target, &bytes))
                    {
                        Ok(()) => {
                            let _ = tx_c.unbounded_send(MultiplexerClientUiEvent::BlobReady {
                                sha256: sha,
                                path: target,
                            });
                        }
                        Err(_) => {
                            let _ = tx_c.unbounded_send(MultiplexerClientUiEvent::BlobFailed {
                                sha256: sha,
                            });
                        }
                    }
                });
            }
        }
    }

    fn apply_remote_grid_snapshot(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        rev: u64,
        meta: GridMeta,
        viewport: GridViewportData,
    ) {
        let sheet_name = meta
            .sheets
            .get(viewport.sheet)
            .map(|s| s.name.as_str())
            .unwrap_or("Sheet1");
        let cells: Vec<(usize, usize, String)> = viewport
            .cells
            .iter()
            .map(|c| {
                let (stored, _) = wire_cell_to_stored(c);
                (c.row, c.col, stored)
            })
            .collect();
        let wb = sheets::grid::model::Workbook::from_cells(sheet_name, cells);
        let mut gd = grid::GridDoc::new(wb, Some("csv".into()), 0, &self.grid_ui.opts);
        if let Some(s) = meta.sheets.get(viewport.sheet) {
            gd.view.frozen_rows = s.frozen_rows;
            gd.view.frozen_cols = s.frozen_cols;
        }
        for c in &viewport.cells {
            if let Some(st) = &c.style {
                let mut fmt = gd.formats.get(c.row, c.col);
                multiplexer_host::apply_wire_cell_style(&mut fmt, st);
                gd.formats.set(c.row, c.col, fmt);
            }
        }
        let opts_has_formulas = viewport
            .cells
            .iter()
            .any(|c| c.raw.as_deref().is_some_and(|r| r.starts_with('=')));
        if opts_has_formulas {
            gd.had_formulas = true;
            let src = multiplexer_host::MultiplexerGridSource {
                wb: &gd.wb,
                sheet: 0,
                others: &gd.xlsx.other_sheets,
            };
            gd.formulas.rebuild(&src);
            gd.formulas.recalc(&src, None);
        }

        if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
            if let Some(r) = doc.remote.as_deref_mut() {
                r.rev = rev;
                r.disconnected = false;
            }
            doc.modified = meta.modified;
            doc.read_only = meta.read_only;
            doc.grid = Some(Box::new(gd));
        }
    }

    fn apply_remote_grid_delta(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        rev: u64,
        delta: GridAppliedDelta,
    ) {
        let invalidate = delta.invalidate_viewport;
        let delta_sheet = delta.sheet;
        if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
            if let Some(r) = doc.remote.as_deref_mut() {
                r.rev = rev;
            }
            if let Some(gd) = doc.grid.as_deref_mut() {
                let sheet = delta.sheet.min(gd.wb.sheets().len().saturating_sub(1));
                let mut changed = Vec::new();
                for c in &delta.cells {
                    let (stored, is_formula) = wire_cell_to_stored(c);
                    if is_formula {
                        gd.had_formulas = true;
                    }
                    gd.wb.set_cell(sheet, c.row, c.col, &stored);
                    if let Some(st) = &c.style {
                        let mut fmt = gd.formats.get(c.row, c.col);
                        multiplexer_host::apply_wire_cell_style(&mut fmt, st);
                        gd.formats.set(c.row, c.col, fmt);
                    }
                    changed.push((c.row, c.col));
                }
                if gd.had_formulas || gd.formulas.formula_count() > 0 {
                    let src = multiplexer_host::MultiplexerGridSource {
                        wb: &gd.wb,
                        sheet,
                        others: &gd.xlsx.other_sheets,
                    };
                    if invalidate {
                        gd.formulas.rebuild(&src);
                    } else {
                        gd.formulas.cells_changed(&src, &changed);
                    }
                    gd.formulas.recalc(&src, None);
                }
                doc.modified = true;
            }
        }
        if invalidate && let Some(conn) = self.multiplexer_clients.connections.get(alias) {
            conn.handle.send(ClientMsg::UpdateViewport {
                buf_id,
                viewport: ViewportHint::Grid {
                    sheet: delta_sheet,
                    row_start: 0,
                    row_end: 200,
                    col_start: 0,
                    col_end: 40,
                },
            });
        }
    }

    // ── Lookup & reconnect helpers ──────────────────────────────────────────

    fn remote_doc_mut(&mut self, alias: &str, remote_buf_id: BufferId) -> Option<&mut Document> {
        self.docs_mut().find(|d| {
            d.remote
                .as_deref()
                .is_some_and(|r| r.host_alias == alias && r.remote_buf_id == remote_buf_id)
        })
    }

    fn is_remote_doc_active(&self, alias: &str, remote_buf_id: BufferId) -> bool {
        self.active
            .remote
            .as_deref()
            .is_some_and(|r| r.host_alias == alias && r.remote_buf_id == remote_buf_id)
    }

    fn mark_host_docs_disconnected(&mut self, alias: &str, disconnected: bool) {
        for doc in self.docs_mut() {
            if let Some(r) = doc.remote.as_deref_mut()
                && r.host_alias == alias
            {
                r.disconnected = disconnected;
                if disconnected {
                    r.remote_peers.clear();
                }
            }
        }
    }

    fn resubscribe_open_docs_for(&mut self, alias: &str, force_snapshot: bool) {
        let mut to_sub = Vec::new();
        for doc in self.docs_mut() {
            if let Some(r) = doc.remote.as_deref_mut()
                && r.host_alias == alias
            {
                let need_full = force_snapshot || r.inflight.is_some() || !r.pending.is_empty();
                if need_full {
                    r.inflight = None;
                    r.pending.clear();
                }
                to_sub.push((r.remote_buf_id, (!need_full).then_some(r.rev)));
            }
        }
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            return;
        };
        for (buf_id, last_seen_rev) in to_sub {
            conn.handle.send(ClientMsg::Subscribe {
                buf_id,
                last_seen_rev,
                viewport: None,
            });
        }
    }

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
                crate::script::EditorCommand::MultiplexerHostStart {
                    transport: String::new(),
                },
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
fn attach_remote_language(doc: &mut Document, path_or_name: &str) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::AccessLevel;
    use crate::multiplexer::transport::AuthPolicy;
    use crate::multiplexer::transport::local_https::LocalHttpsTransport;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[gpui::test]
    fn two_editors_pair_sync_host_colon_name_buffers_and_edit_bidirectionally(
        cx: &mut gpui::TestAppContext,
    ) {
        test_context(cx);
        let host_ed = cx.new(Editor::new);
        let client_ed = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

        // Host opens notes.txt, sheet.csv, bin.dat, then focuses host.rs; creates pairing QR.
        let (pair_uri, qr_path) = host_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("notes.txt".into(), None, "hello"));
            let wb = sheets::grid::model::Workbook::from_cells(
                "Sheet1",
                vec![(0, 0, "42".into()), (1, 0, "58".into())],
            );
            let mut gdoc = make_document("sheet.csv".into(), None, "");
            gdoc.grid = Some(Box::new(grid::GridDoc::new(
                wb,
                Some("csv".into()),
                0,
                &e.grid_ui.opts,
            )));
            e.switch_to_doc(gdoc);
            let mut hdoc = make_document("bin.dat".into(), None, "");
            hdoc.hex = Some(Box::new(hexbuf::HexDoc::new(vec![1, 2, 3, 4])));
            e.switch_to_doc(hdoc);
            e.switch_to_doc(make_document("host.rs".into(), None, "fn main() {}"));

            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "pair-only".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            let (pairing, qr) = e
                .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
                .unwrap();
            (pairing.uri, qr)
        });

        // Verify crisp PNG QR file was written.
        let qr_bytes = std::fs::read(&qr_path).unwrap();
        assert_eq!(&qr_bytes[..8], b"\x89PNG\r\n\x1a\n");

        // Client pairs & connects using the macros+pair:// URI.
        client_ed.update(cx, |e, cx| {
            e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
        });

        // Pump until client connects and receives host's BufferList.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = client_ed.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("workstation")
                    .is_some_and(|c| c.connected && !c.remote_buffers.is_empty())
            });
            if ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client did not connect & receive BufferList"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Open remote text, grid, and hex buffers (`workstation:notes.txt`, etc.).
        client_ed.update(cx, |e, cx| {
            e.multiplexer_open_remote_buffer("workstation", "sheet.csv", cx);
            e.multiplexer_open_remote_buffer("workstation", "bin.dat", cx);
            e.multiplexer_open_remote_buffer("workstation", "notes.txt", cx);
            assert_eq!(e.active.name, "workstation:notes.txt");
        });

        // Pump until all three snapshots arrive.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let synced = client_ed.read_with(cx, |e, _| {
                let text_ok = e.active.buffer.full_text() == "hello";
                let grid_ok = e
                    .doc_by_name("workstation:sheet.csv")
                    .and_then(|d| d.grid.as_ref())
                    .is_some_and(|g| g.wb.cell(0, 0, 0) == "42");
                let hex_ok = e
                    .doc_by_name("workstation:bin.dat")
                    .and_then(|d| d.hex.as_ref())
                    .is_some_and(|h| h.data.bytes() == [1, 2, 3, 4]);
                text_ok && grid_ok && hex_ok
            });
            if synced {
                break;
            }
            assert!(Instant::now() < deadline, "remote snapshots did not arrive");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Client edits `workstation:notes.txt` locally -> propagates to inactive `notes.txt` on host!
        client_ed.update(cx, |e, _| {
            e.apply_tracked_replace(5..5, " world");
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_updated = host_ed.read_with(cx, |e, _| {
                e.active.name == "host.rs"
                    && e.doc_by_name("notes.txt")
                        .is_some_and(|d| d.buffer.full_text() == "hello world")
            });
            if host_updated {
                break;
            }
            assert!(Instant::now() < deadline, "client edit did not reach host");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Clean shutdown.
        client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
        host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
    }

    #[gpui::test]
    fn multiplexer_syncs_tab_groups_split_panes_and_new_tab_group_bidirectionally(
        cx: &mut gpui::TestAppContext,
    ) {
        test_context(cx);
        let host_ed = cx.new(Editor::new);
        let client_ed = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

        // Host has a SINGLE tab group with a horizontal split pane containing two buffers.
        let pair_uri = host_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document(
                "left.rs".into(),
                Some(PathBuf::from("/work/proj/left.rs")),
                "fn left() {}",
            ));
            let right_pane = e.next_pane_id;
            e.split_window(SplitAxis::Horizontal, cx);
            e.select_pane(right_pane, cx);
            e.switch_to_doc(make_document(
                "right.rs".into(),
                Some(PathBuf::from("/work/proj/right.rs")),
                &(0..80)
                    .map(|i| format!("// line {i}\n"))
                    .collect::<String>(),
            ));
            e.line_height = px(20.0);
            e.viewport_height = px(200.0);
            assert_eq!(e.workspace_tabs.len(), 1);
            assert_eq!(e.layout.leaves().len(), 2);

            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "pair-only".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            let (pairing, _) = e
                .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
                .unwrap();
            pairing.uri
        });

        // Client also has a local buffer so we can verify switching back to Default preserves it.
        client_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("local.rs".into(), None, "local"));
            e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
        });

        // Pump until client connects and receives BufferList with the host's tab group.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = client_ed.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("workstation")
                    .is_some_and(|c| c.connected && !c.remote_tab_groups.is_empty())
            });
            if ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client did not receive host tab_groups"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Switching to the remote host honors the server's single tab group + split pane!
        client_ed.update(cx, |e, cx| {
            e.buffer_switcher_select_host(Some("workstation"), cx);
            assert_eq!(
                e.layout.leaves().len(),
                2,
                "client should mirror server's 2-pane split"
            );
            let pane_bufs: Vec<String> = e.panes.iter().map(|p| p.buffer.clone()).collect();
            assert!(pane_bufs.contains(&"workstation:left.rs".to_string()));
            assert!(pane_bufs.contains(&"workstation:right.rs".to_string()));

            let tabs = e.titlebar_tabs();
            assert_eq!(
                tabs.len(),
                1,
                "client should show 1 tab group instead of 1 tab per buffer: {tabs:?}"
            );
            assert_eq!(tabs[0].label.as_ref(), "proj");
            assert_eq!(tabs[0].icons.len(), 2);
            assert_eq!(tabs[0].buffers.len(), 2);
            assert!(matches!(
                &tabs[0].target,
                TitlebarTabTarget::RemoteTabGroup { alias, .. } if alias == "workstation"
            ));
        });

        // Wait for both remote buffer snapshots to populate.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let synced = client_ed.read_with(cx, |e, _| {
                e.doc_by_name("workstation:left.rs")
                    .is_some_and(|d| d.buffer.full_text() == "fn left() {}")
                    && e.doc_by_name("workstation:right.rs")
                        .is_some_and(|d| d.buffer.full_text().starts_with("// line 0\n"))
            });
            if synced {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "split buffer snapshots did not arrive"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Scrolling on the client updates the server's scroll position proportionally by line!
        client_ed.update(cx, |e, _| {
            assert_eq!(e.active.name, "workstation:right.rs");
            e.line_height = px(16.0);
            e.viewport_height = px(160.0);
            e.active.scroll_offset = px(240.0); // 15 lines at 16px/line
            e.multiplexer_client_sync_active_scroll();
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_scroll = host_ed.read_with(cx, |e, _| f32::from(e.active.scroll_offset));
            // Host line_height = 20px -> 15 lines = 300px.
            if (host_scroll - 300.0).abs() < 1.0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client scroll did not update server scroll (host_scroll={host_scroll})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Switching back to Default restores the local workspace intact.
        client_ed.update(cx, |e, cx| {
            e.buffer_switcher_select_host(None, cx);
            assert_eq!(e.active.name, "local.rs");
            assert_eq!(e.layout.leaves().len(), 1);
            // Switching back to workstation restores the 2-pane remote split.
            e.buffer_switcher_select_host(Some("workstation"), cx);
            assert_eq!(e.layout.leaves().len(), 2);
        });

        // Client adds a split pane -> server adds the split pane and broadcasts back!
        client_ed.update(cx, |e, cx| {
            e.new_window_buffer(SplitAxis::Vertical, cx);
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_has_3 = host_ed.read_with(cx, |e, _| e.layout.leaves().len() == 3);
            let client_has_3 = client_ed.read_with(cx, |e, _| e.layout.leaves().len() == 3);
            if host_has_3 && client_has_3 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client split pane did not sync to server and back (host_has_3={host_has_3}, client_has_3={client_has_3})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Client closes the newly added split pane -> server closes it and syncs back!
        client_ed.update(cx, |e, cx| {
            e.delete_window(cx);
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_has_2 = host_ed.read_with(cx, |e, _| e.layout.leaves().len() == 2);
            let client_has_2 = client_ed.read_with(cx, |e, _| e.layout.leaves().len() == 2);
            if host_has_2 && client_has_2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client close pane did not sync to server and back"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Client clicks '+' (new tab group) -> server creates a 2nd tab group without
        // stealing host focus, and client switches to the new tab group!
        let host_active_before = host_ed.read_with(cx, |e, _| e.active_workspace_idx);
        client_ed.update(cx, |e, cx| {
            e.new_workspace_tab_with_action(NewBufferMenuAction::NewEmptyBuffer, cx);
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_tabs = host_ed.read_with(cx, |e, _| e.workspace_tabs.len());
            let client_tabs = client_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
            let client_panes = client_ed.read_with(cx, |e, _| e.layout.leaves().len());
            if host_tabs == 2 && client_tabs == 2 && client_panes == 1 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client '+' new tab group did not sync (host_tabs={host_tabs}, client_tabs={client_tabs}, client_panes={client_panes})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Host's own active tab group was not hijacked.
        assert_eq!(
            host_ed.read_with(cx, |e, _| e.active_workspace_idx),
            host_active_before
        );

        // Client switches back to Tab Group 1 via titlebar tab activation -> 2-pane split restored!
        client_ed.update(cx, |e, cx| {
            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 2);
            assert!(!tabs[0].active);
            assert!(tabs[1].active);
            let first_target = tabs[0].target.clone();
            e.titlebar_tab_activate(&first_target, cx);
            assert_eq!(e.layout.leaves().len(), 2);
            let tabs_after = e.titlebar_tabs();
            assert!(tabs_after[0].active);
            assert!(!tabs_after[1].active);
        });

        // Running a Scheme function (like `compile` or a custom server command)
        // via M-x on the client executes ON THE SERVER and returns its echo / prompt!
        host_ed.update(cx, |e, _| {
            let _ = e.script.eval_collecting_within(
                r#"(define (server-only-greet) (message (string-append "hello-from-server:" (current-buffer))))"#,
                Duration::from_secs(2),
            );
        });
        client_ed.update(cx, |e, cx| {
            e.open_minibuffer(
                "M-x ",
                MinibufferPurpose::ExecuteCommand,
                "server-only-greet",
                cx,
            );
            e.mb_submit(cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let got_echo = client_ed.read_with(cx, |e, _| {
                e.status.as_ref().starts_with("hello-from-server:")
            });
            if got_echo {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "remote M-x function did not execute on server (status={:?})",
                client_ed.read_with(cx, |e, _| e.status.to_string())
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Clean shutdown.
        client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
        host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
    }

    #[gpui::test]
    fn client_new_tab_group_spawn_terminal_open_file_and_close_preserve_host_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        test_context(cx);
        let host_ed = cx.new(Editor::new);
        let client_ed = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

        let tmp =
            std::env::temp_dir().join(format!("macros-mux-tab-groups-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let remote_file = tmp.join("extra.rs");
        std::fs::write(&remote_file, "pub fn extra() {}\n").unwrap();

        // Host starts in single-workspace, single-pane mode with 3 Primary local
        // buffers (`a.rs`, `b.rs` active, `c.rs`) plus `*multiplexer-log*`.
        let pair_uri = host_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("a.rs".into(), None, "a\n"));
            e.switch_to_doc(make_document("b.rs".into(), None, "b\n"));
            e.switch_to_doc(make_document("c.rs".into(), None, "c\n"));
            e.switch_to_buffer("b.rs", cx);
            e.append_to_log_buffer("*multiplexer-log*", "host booted");

            assert_eq!(e.workspace_tabs.len(), 1);
            let initial_tabs: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(
                initial_tabs,
                vec!["a.rs", "b.rs", "c.rs"],
                "*multiplexer-log* must not appear as a primary tab"
            );

            // Define a custom Scheme command for testing synchronous command tab groups.
            let _ = e.script.eval_collecting_within(
                r#"(define (open-test-dash) (render-buffer "*test-dash*" "test-dash-mode" "DASH\n" '()))"#,
                Duration::from_secs(2),
            );

            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "pair-only".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            let (pairing, _) = e
                .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
                .unwrap();
            pairing.uri
        });

        client_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("local.rs".into(), None, "local"));
            e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = client_ed.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("workstation")
                    .is_some_and(|c| c.connected && c.remote_buffers.len() >= 3)
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "client did not receive buffers");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Client opens the host (single-workspace mode): sees [a.rs, b.rs, c.rs].
        client_ed.update(cx, |e, cx| {
            e.buffer_switcher_select_host(Some("workstation"), cx);
            let client_tabs: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(client_tabs, vec!["a.rs", "b.rs", "c.rs"]);
        });

        // 1. Client clicks '+' to create a new empty buffer tab group!
        //    Host MUST keep ALL existing tabs [a.rs, b.rs, c.rs] visible AND keep
        //    host focus on b.rs; client MUST switch to the new [No Name] tab!
        client_ed.update(cx, |e, cx| {
            e.new_workspace_tab_with_action(NewBufferMenuAction::NewEmptyBuffer, cx);
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_tabs: Vec<String> = host_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect()
            });
            let client_active = client_ed.read_with(cx, |e, _| e.active.name.clone());
            let client_tabs: Vec<String> = client_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect()
            });
            if host_tabs == vec!["a.rs", "b.rs", "c.rs", "[No Name]"]
                && client_tabs == vec!["a.rs", "b.rs", "c.rs", "[No Name]"]
                && client_active == "workstation:[No Name]"
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "existing host tabs were hidden or client switched to wrong tab (host_tabs={host_tabs:?}, client_tabs={client_tabs:?}, client_active={client_active})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host_ed.read_with(cx, |e, _| e.active.name.clone()), "b.rs");

        // 2. Client spawns a terminal via SpawnTerminal AND opens a remote file via
        //    OpenFile while structured tab groups are active: BOTH must immediately
        //    appear in the host's and client's tab bars!
        client_ed.update(cx, |e, cx| {
            e.multiplexer_spawn_remote_terminal("workstation", None, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_has_5 = host_ed.read_with(cx, |e, _| e.titlebar_tabs().len() == 5);
            let client_in_term_group = client_ed.read_with(cx, |e, _| {
                e.active_remote_tab_group().is_some()
                    && e.titlebar_tabs().len() == 5
                    && e.titlebar_tabs().iter().any(|t| t.active)
            });
            if host_has_5 && client_in_term_group {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "SpawnTerminal did not appear in host/client tab bars (host={:?}, client={:?})",
                host_ed.read_with(cx, |e, _| e
                    .titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect::<Vec<_>>()),
                client_ed.read_with(cx, |e, _| e
                    .titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect::<Vec<_>>())
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // Spawned host terminal must be in `term` major mode (not `fundamental`).
        host_ed.read_with(cx, |e, _| {
            let term_doc = e
                .docs()
                .find(|d| d.special.as_deref() == Some("term"))
                .expect("spawned terminal doc");
            assert_eq!(term_doc.modes.major(), "term");
        });

        client_ed.update(cx, |e, cx| {
            e.multiplexer_open_remote_file("workstation", &remote_file.to_string_lossy(), cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_has_extra = host_ed.read_with(cx, |e, _| {
                e.titlebar_tabs().iter().any(|t| t.label == "extra.rs")
            });
            let client_has_extra = client_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .iter()
                    .any(|t| t.label == "extra.rs" && t.active)
            });
            if host_has_extra && client_has_extra {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "OpenFile did not appear in host/client tab bars"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // 3. Client opens a Scratch tab group (`show_non_primary: true`) AND a
        //    Command tab group (`open-test-dash`): both must appear on BOTH host
        //    and client without stealing host focus from `b.rs`.
        client_ed.update(cx, |e, cx| {
            e.new_workspace_tab_with_action(NewBufferMenuAction::Scratch, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_has_scratch = host_ed.read_with(cx, |e, _| {
                e.titlebar_tabs().iter().any(|t| t.label == "*scratch*")
            });
            let client_has_scratch = client_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .iter()
                    .any(|t| t.label == "*scratch*" && t.active)
            });
            if host_has_scratch && client_has_scratch {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "*scratch* tab group did not sync show_non_primary to client"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        client_ed.update(cx, |e, cx| {
            e.new_workspace_tab_with_action(
                NewBufferMenuAction::Command {
                    name: "open-test-dash".into(),
                    arg: None,
                },
                cx,
            );
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_has_dash = host_ed.read_with(cx, |e, _| {
                e.titlebar_tabs().iter().any(|t| t.label == "*test-dash*")
            });
            let client_has_dash = client_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .iter()
                    .any(|t| t.label == "*test-dash*" && t.active)
            });
            if host_has_dash && client_has_dash {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Command new tab group did not run synchronously inside target tab group"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // Host focus STILL remained on `b.rs` throughout!
        assert_eq!(host_ed.read_with(cx, |e, _| e.active.name.clone()), "b.rs");

        // 4. Client closes the `extra.rs` remote tab group via titlebar close:
        //    host removes that workspace tab cleanly without leaving duplicates!
        let tabs_before_close = host_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
        client_ed.update(cx, |e, cx| {
            let target = e
                .titlebar_tabs()
                .into_iter()
                .find(|t| t.label == "extra.rs")
                .expect("extra.rs tab")
                .target;
            e.titlebar_tab_close(&target, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_tabs: Vec<String> = host_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect()
            });
            let client_tabs: Vec<String> = client_ed.read_with(cx, |e, _| {
                e.titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect()
            });
            if host_tabs.len() == tabs_before_close - 1
                && !host_tabs.iter().any(|l| l == "extra.rs")
                && !client_tabs.iter().any(|l| l == "extra.rs")
                && host_tabs.iter().filter(|l| l.as_str() == "b.rs").count() == 1
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "closing remote tab group left ghost/duplicate tabs (host={host_tabs:?}, client={client_tabs:?})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host_ed.read_with(cx, |e, _| e.active.name.clone()), "b.rs");

        client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
        host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn client_eval_and_split_on_unattached_buffer_do_not_hijack_host_tab(
        cx: &mut gpui::TestAppContext,
    ) {
        test_context(cx);
        let host_ed = cx.new(Editor::new);
        let client_ed = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

        // Host is in single-workspace single-pane mode with `a.rs` (inactive) and `b.rs` (active).
        let pair_uri = host_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("a.rs".into(), None, "fn a() {}\n"));
            e.switch_to_doc(make_document("b.rs".into(), None, "fn b() {}\n"));
            let _ = e.script.eval_collecting_within(
                r#"(define (echo-current) (message (string-append "buf=" (current-buffer))))"#,
                Duration::from_secs(2),
            );
            assert_eq!(e.workspace_tabs.len(), 1);
            assert_eq!(e.active.name, "b.rs");

            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "pair-only".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            let (pairing, _) = e
                .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
                .unwrap();
            pairing.uri
        });

        client_ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("local.rs".into(), None, "local"));
            e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = client_ed.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("workstation")
                    .is_some_and(|c| c.connected && c.remote_buffers.len() >= 2)
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "client did not connect");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Client opens `a.rs` (which is inactive on the host!).
        client_ed.update(cx, |e, cx| {
            e.multiplexer_open_remote_buffer("workstation", "a.rs", cx);
            assert_eq!(e.active.name, "workstation:a.rs");
        });

        // 1. Client runs `M-x echo-current` on `a.rs`: MUST report `buf=a.rs` to
        //    client without overwriting host's active pane (`b.rs`)!
        client_ed.update(cx, |e, cx| {
            e.open_minibuffer(
                "M-x ",
                MinibufferPurpose::ExecuteCommand,
                "echo-current",
                cx,
            );
            e.mb_submit(cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let got = client_ed.read_with(cx, |e, _| e.status.as_ref() == "buf=a.rs");
            if got {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client did not get buf=a.rs echo"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            host_ed.read_with(cx, |e, _| e.active.name.clone()),
            "b.rs",
            "EvalCommand on unattached remote buffer must not overwrite host active pane"
        );

        // 2. Client splits `a.rs` (`new_window_buffer`): host must promote `a.rs`
        //    and split `a.rs`'s tab group while leaving host's active `b.rs` tab
        //    single-pane and visible!
        client_ed.update(cx, |e, cx| {
            e.new_window_buffer(SplitAxis::Vertical, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let host_tabs_len = host_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
            let client_panes = client_ed.read_with(cx, |e, _| e.layout.leaves().len());
            let client_tabs_len = client_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
            if host_tabs_len == 2 && client_panes == 2 && client_tabs_len == 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "split on unattached buffer did not sync (host_tabs={host_tabs_len}, client_panes={client_panes}, client_tabs={client_tabs_len})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Host's own active tab group MUST still be single-pane `b.rs`, and `a.rs`
        // is in the other 2-pane split tab group!
        host_ed.read_with(cx, |e, _| {
            assert_eq!(e.active.name, "b.rs");
            assert_eq!(e.layout.leaves().len(), 1);
            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 2);
            assert!(tabs.iter().any(|t| t.label == "b.rs" && t.active));
            assert!(tabs.iter().any(|t| t.buffers.len() == 2 && !t.active));
        });

        client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
        host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
    }
}
