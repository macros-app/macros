//! Title-bar workspace/buffer switcher dropdown state, per-host buffer pill
//! tabs, filtering, and keyboard/click interaction for [`Editor`].

use std::collections::{BTreeMap, HashSet};

use gpui::{Context, SharedString};

use crate::multiplexer::config::{SavedHost, load_hosts};
use crate::multiplexer::multiplexer_state_dir;
use crate::tab_icons::{TabIcon, TabIconInput, resolve_tab_icon};

use super::*;

/// Maximum scrollable viewport height (px) for the built-in workspace/buffer
/// switcher popover before its buffer list begins to scroll (~10 buffers + headers).
pub(crate) const BUFFER_SWITCHER_MAX_HEIGHT: f32 = 312.0;
/// Fixed height (px) of the search bar at the top of the buffer switcher.
pub(crate) const BUFFER_SWITCHER_SEARCH_HEIGHT: f32 = 38.0;
/// Fixed height (px) of each host section header ("This Mac", remote hosts).
pub(crate) const BUFFER_SWITCHER_HEADER_HEIGHT: f32 = 28.0;
/// Fixed height (px) of each buffer / status row in the buffer switcher.
pub(crate) const BUFFER_SWITCHER_ROW_HEIGHT: f32 = 26.0;
/// Trailing spacing (px) after each host section in the buffer switcher.
pub(crate) const BUFFER_SWITCHER_GROUP_GAP: f32 = 4.0;
/// Fixed height (px) of each pinned footer row ("Show Special Buffers",
/// "Add Remote Host…").
pub(crate) const BUFFER_SWITCHER_FOOTER_ROW_HEIGHT: f32 = 28.0;
/// Total pinned footer chrome (1px hairline + 8px vertical padding + 2 rows).
const BUFFER_SWITCHER_FOOTER_HEIGHT: f32 = 9.0 + 2.0 * BUFFER_SWITCHER_FOOTER_ROW_HEIGHT;
/// Vertical chrome overhead (px) for the buffer switcher panel (borders + bottom margin).
const BUFFER_SWITCHER_CHROME_PADDING: f32 = 20.0;

/// Platform-appropriate label for the local computer section in the switcher.
pub(crate) fn local_computer_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "This Mac"
    }
    #[cfg(target_os = "windows")]
    {
        "This PC"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "This Computer"
    }
}

/// Extract a concise host authority from a multiplexer URL for pill subtitles
/// and filter matching (e.g. `https://host.ts.net/` -> `host.ts.net`).
fn host_display_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// Whether a buffer name follows the Emacs `*special*` naming convention
/// (stripping any `host:` multiplexer prefix and trailing `<n>` uniquifier).
fn is_special_buffer_name(name: &str) -> bool {
    let bare = name.split_once(':').map_or(name, |(_, r)| r);
    let base = bare
        .rsplit_once('<')
        .filter(|(_, suffix)| suffix.ends_with('>') && suffix.len() > 1)
        .map_or(bare, |(prefix, _)| prefix);
    base.starts_with('*') && base.ends_with('*') && base.len() > 1
}

/// Whether a local/proxy [`Document`] is a special buffer (hidden from the
/// title-bar tabs and switcher unless `show_special_buffers` is enabled).
/// Terminals are treated as normal user buffers and are always shown.
fn is_special_doc(doc: &Document) -> bool {
    if buffers::is_terminal_doc(doc) {
        return false;
    }
    doc.special.is_some() || is_special_buffer_name(&doc.name)
}

/// Whether a remote [`BufferSummary`] is a special buffer (hidden unless
/// `show_special_buffers` is enabled). Remote terminals are always shown.
fn is_special_remote_summary(summary: &crate::multiplexer::protocol::BufferSummary) -> bool {
    if summary.kind == crate::multiplexer::BufferKind::Terminal
        || summary.special_mode.as_deref() == Some("term")
        || matches!(summary.major_mode.as_str(), "term" | "term-mode")
    {
        return false;
    }
    summary.kind == crate::multiplexer::BufferKind::Special
        || summary.special_mode.is_some()
        || is_special_buffer_name(&summary.name)
}

/// Persistent editor state for the title-bar workspace/buffer switcher pill.
#[derive(Default)]
pub(crate) struct BufferSwitcherState {
    pub(crate) open: bool,
    pub(crate) filter: String,
    pub(crate) cursor: usize,
    /// Keyboard-selected index into the filtered selectable rows.
    pub(crate) selected: Option<usize>,
    /// Vertical scroll offset in pixels over the scrollable group+row content.
    pub(crate) scroll_offset: f32,
    /// Whether special buffers (`*scratch*`, `*Messages*`, `*magit*`, etc.)
    /// appear in the title-bar tab strip and workspace dropdown. Off by default.
    pub(crate) show_special_buffers: bool,
    /// Cached saved remote multiplexer hosts from `hosts.json` (never read in `render`).
    pub(crate) saved_hosts: Vec<SavedHost>,
}

/// Connection status of a host group in the buffer switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferSwitcherHostStatus {
    Local,
    Connected,
    Connecting,
    Offline,
}

/// Action executed when a selectable row in the buffer switcher is clicked or
/// chosen with Enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufferSwitcherRowAction {
    SwitchLocal(String),
    OpenRemote {
        alias: String,
        remote_name: String,
    },
    SwitchLocalProxy(String),
    ConnectHost {
        alias: String,
        url: String,
        token: Option<String>,
        fingerprint: Option<String>,
    },
}

/// One row inside a host section of the buffer switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferSwitcherRow {
    pub label: SharedString,
    pub icon: Option<TabIcon>,
    pub dimmed: bool,
    pub modified: bool,
    pub active: bool,
    /// Index into the flattened selectable rows (`None` for non-interactive status lines).
    pub selectable_index: Option<usize>,
    pub action: Option<BufferSwitcherRowAction>,
}

/// One host section ("This Mac" or a remote multiplexer host) in the buffer switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferSwitcherGroup {
    /// `None` for the local computer, `Some(alias)` for a remote multiplexer host.
    pub host_alias: Option<String>,
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub status: BufferSwitcherHostStatus,
    pub rows: Vec<BufferSwitcherRow>,
}

/// Render snapshot of the title-bar workspace/buffer switcher pill and popover.
#[derive(Debug, Clone)]
pub struct BufferSwitcherView {
    pub trigger_label: SharedString,
    pub trigger_subtitle: Option<SharedString>,
    pub trigger_remote: bool,
    pub open: bool,
    pub show_special_buffers: bool,
    pub filter: String,
    pub cursor: usize,
    pub selected: Option<usize>,
    pub groups: Vec<BufferSwitcherGroup>,
    pub content_height: f32,
    pub max_viewport_height: f32,
    pub scroll_offset: f32,
}

/// Shorten a filesystem path by replacing the user's home directory prefix with `~`.
fn shorten_home_path(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home_str = home.to_string_lossy();
        let home_trimmed = home_str.trim_end_matches(['/', '\\']);
        if !home_trimmed.is_empty() && raw.starts_with(home_trimmed) {
            let rest = &raw[home_trimmed.len()..];
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('/') || rest.starts_with('\\') {
                return format!("~{rest}");
            }
        }
    }
    raw.into_owned()
}

/// Target buffer or workspace represented by a title-bar pill tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitlebarTabTarget {
    Workspace {
        id: u64,
    },
    Local {
        name: String,
    },
    Remote {
        alias: String,
        buf_id: u64,
        remote_name: String,
    },
    LocalProxy {
        full_name: String,
        remote_name: String,
    },
}

/// One buffer/panel entry displayed in a title-bar tab's hover popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlebarTabBufferItem {
    pub title: SharedString,
    pub icon: TabIcon,
    pub active: bool,
    pub running: bool,
    pub pane_id: Option<usize>,
}

/// One pill tab rendered to the right of the main workspace switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlebarTab {
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub icon: TabIcon,
    /// Ordered panel icons (first buffer opened first). When `icons.len() >= 2`,
    /// rendered as a collapsed tilted stack.
    pub icons: Vec<TabIcon>,
    /// Buffers/panels inside this tab, shown in the hover popover.
    pub buffers: Vec<TitlebarTabBufferItem>,
    pub active: bool,
    pub modified: bool,
    pub dimmed: bool,
    pub target: TitlebarTabTarget,
}

/// Geometry for one selectable row inside the buffer switcher scroll area.
#[derive(Debug, Clone, Copy)]
struct SelectableSpan {
    header_top: f32,
    is_first_in_group: bool,
    row_top: f32,
    row_bottom: f32,
    active: bool,
}

/// Maximum scrollable viewport height (px) for the buffer switcher popover in a
/// window of height `window_height` when anchored `top_offset` px from the top.
pub(crate) fn buffer_switcher_max_viewport_height(window_height: f32, top_offset: f32) -> f32 {
    let chrome = top_offset
        + BUFFER_SWITCHER_SEARCH_HEIGHT
        + BUFFER_SWITCHER_FOOTER_HEIGHT
        + BUFFER_SWITCHER_CHROME_PADDING;
    let available = (window_height - chrome).max(BUFFER_SWITCHER_ROW_HEIGHT);
    available.min(BUFFER_SWITCHER_MAX_HEIGHT)
}

/// Compute total pixel height and per-selectable-row vertical spans for
/// `groups`. Shared between rendering, scrolling, and keyboard navigation so
/// pixel offsets never drift.
fn buffer_switcher_layout(groups: &[BufferSwitcherGroup]) -> (f32, Vec<SelectableSpan>) {
    let mut y = 0.0f32;
    let mut spans = Vec::new();
    for group in groups {
        let header_top = y;
        y += BUFFER_SWITCHER_HEADER_HEIGHT;
        let mut first_selectable = true;
        for row in &group.rows {
            let row_top = y;
            y += BUFFER_SWITCHER_ROW_HEIGHT;
            let row_bottom = y;
            if row.selectable_index.is_some() {
                spans.push(SelectableSpan {
                    header_top,
                    is_first_in_group: first_selectable,
                    row_top,
                    row_bottom,
                    active: row.active,
                });
                first_selectable = false;
            }
        }
        y += BUFFER_SWITCHER_GROUP_GAP;
    }
    (y, spans)
}

fn buffer_switcher_max_scroll(content_height: f32, viewport_height: f32) -> f32 {
    (content_height - viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT)).max(0.0)
}

impl Editor {
    // --- Built-in workspace / buffer switcher pill ---------------------------

    /// Refresh the cached saved multiplexer hosts from `hosts.json`.
    pub(crate) fn buffer_switcher_refresh_saved_hosts(&mut self) {
        self.buffer_switcher.saved_hosts = load_hosts(&multiplexer_state_dir());
    }

    fn buffer_switcher_fold(&mut self) {
        self.buffer_switcher.open = false;
        self.buffer_switcher.filter.clear();
        self.buffer_switcher.cursor = 0;
        self.buffer_switcher.selected = None;
        self.buffer_switcher.scroll_offset = 0.0;
    }

    pub(super) fn buffer_switcher_fold_menu(&mut self) {
        self.buffer_switcher_fold();
    }

    /// Resolve the squircle [`TabIcon`] for a local or remote-proxy [`Document`].
    pub(super) fn tab_icon_for_doc(&self, doc: &Document) -> TabIcon {
        let is_terminal = buffers::is_terminal_doc(doc);
        let active_agent = if is_terminal && doc.remote.is_none() {
            self.terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .and_then(|t| t.active_agent())
        } else {
            None
        };
        let display_name = doc
            .remote
            .as_deref()
            .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
        let path_str = doc.path.as_ref().map(|p| p.to_string_lossy());
        let is_grid = doc.grid.is_some()
            || doc
                .remote
                .as_deref()
                .is_some_and(|r| r.kind == crate::multiplexer::BufferKind::Grid);
        let is_hex = doc.hex.is_some()
            || doc
                .remote
                .as_deref()
                .is_some_and(|r| r.kind == crate::multiplexer::BufferKind::Hex);
        resolve_tab_icon(TabIconInput {
            name: display_name,
            path: path_str.as_deref(),
            major_mode: doc.modes.major(),
            special_mode: doc.special.as_deref(),
            is_terminal,
            is_grid,
            is_hex,
            active_agent,
        })
    }

    /// Resolve the squircle [`TabIcon`] for a remote multiplexer [`BufferSummary`].
    fn tab_icon_for_remote_summary(
        &self,
        summary: &crate::multiplexer::protocol::BufferSummary,
    ) -> TabIcon {
        let is_terminal = summary.kind == crate::multiplexer::BufferKind::Terminal
            || summary.special_mode.as_deref() == Some("term")
            || matches!(summary.major_mode.as_str(), "term" | "term-mode");
        let is_grid = summary.kind == crate::multiplexer::BufferKind::Grid;
        let is_hex = summary.kind == crate::multiplexer::BufferKind::Hex;
        resolve_tab_icon(TabIconInput {
            name: &summary.name,
            path: summary.path.as_deref(),
            major_mode: &summary.major_mode,
            special_mode: summary.special_mode.as_deref(),
            is_terminal,
            is_grid,
            is_hex,
            active_agent: None,
        })
    }

    /// Resolve the squircle [`TabIcon`] for the buffer displayed in pane `pane_id`.
    pub(super) fn pane_tab_icon(&self, pane_id: usize) -> TabIcon {
        self.tab_icon_for_doc(self.pane_doc(pane_id))
    }

    /// Build the filtered host groups and selectable actions for the buffer
    /// switcher from the editor's live local buffers, active remote multiplexer
    /// connections, and cached saved remote hosts.
    fn buffer_switcher_groups(&self) -> (Vec<BufferSwitcherGroup>, Vec<BufferSwitcherRowAction>) {
        let needle = self.buffer_switcher.filter.trim().to_lowercase();
        let filtering = !needle.is_empty();
        let show_special = self.buffer_switcher.show_special_buffers;
        let mut groups = Vec::new();
        let mut actions = Vec::new();

        let matches_filter = |host_label: &str, host_sub: Option<&str>, row_label: &str| {
            !filtering
                || row_label.to_lowercase().contains(&needle)
                || host_label.to_lowercase().contains(&needle)
                || host_sub.is_some_and(|s| s.to_lowercase().contains(&needle))
        };

        // 1. Local computer ("This Mac" / "This PC" / "This Computer").
        let local_label = local_computer_label();
        let mut local_docs: Vec<&Document> = self
            .docs()
            .filter(|d| d.remote.is_none() && (show_special || !is_special_doc(d)))
            .collect();
        local_docs.sort_by_key(|d| d.id);

        let mut local_rows = Vec::new();
        for doc in local_docs {
            if matches_filter(local_label, None, &doc.name) {
                let sel_idx = actions.len();
                actions.push(BufferSwitcherRowAction::SwitchLocal(doc.name.clone()));
                local_rows.push(BufferSwitcherRow {
                    label: doc.name.clone().into(),
                    icon: Some(self.tab_icon_for_doc(doc)),
                    dimmed: false,
                    modified: doc.modified,
                    active: doc.id == self.active.id,
                    selectable_index: Some(sel_idx),
                    action: Some(BufferSwitcherRowAction::SwitchLocal(doc.name.clone())),
                });
            }
        }
        if local_rows.is_empty() && !filtering {
            local_rows.push(BufferSwitcherRow {
                label: SharedString::from("No open buffers"),
                icon: None,
                dimmed: true,
                modified: false,
                active: false,
                selectable_index: None,
                action: None,
            });
        }
        if !local_rows.is_empty() {
            groups.push(BufferSwitcherGroup {
                host_alias: None,
                label: SharedString::from(local_label),
                subtitle: None,
                status: BufferSwitcherHostStatus::Local,
                rows: local_rows,
            });
        }

        // 2. Remote multiplexer hosts (connected, connecting, saved/offline, and
        //    any host that still has locally-open proxy buffers).
        let mut remote_docs_by_host: BTreeMap<String, Vec<&Document>> = BTreeMap::new();
        for doc in self.docs() {
            if let Some(remote) = doc.remote.as_deref() {
                remote_docs_by_host
                    .entry(remote.host_alias.clone())
                    .or_default()
                    .push(doc);
            }
        }
        for docs in remote_docs_by_host.values_mut() {
            docs.sort_by_key(|d| d.id);
        }

        let mut host_aliases: Vec<String> = Vec::new();
        let mut seen_aliases: HashSet<String> = HashSet::new();
        for alias in self.multiplexer_clients.connections.keys() {
            if seen_aliases.insert(alias.clone()) {
                host_aliases.push(alias.clone());
            }
        }
        for saved in &self.buffer_switcher.saved_hosts {
            if seen_aliases.insert(saved.alias.clone()) {
                host_aliases.push(saved.alias.clone());
            }
        }
        for alias in remote_docs_by_host.keys() {
            if seen_aliases.insert(alias.clone()) {
                host_aliases.push(alias.clone());
            }
        }
        host_aliases.sort_by_key(|a| a.to_lowercase());

        let active_remote = self.active.remote.as_deref().map(|r| {
            (
                r.host_alias.as_str(),
                r.remote_buf_id,
                r.remote_name.as_str(),
            )
        });

        for alias in host_aliases {
            let conn = self.multiplexer_clients.connections.get(&alias);
            let saved = self
                .buffer_switcher
                .saved_hosts
                .iter()
                .find(|h| h.alias == alias);
            let url_opt = conn
                .map(|c| c.url.as_str())
                .or_else(|| saved.map(|s| s.url.as_str()));
            let host_sub = url_opt
                .map(host_display_from_url)
                .filter(|s| !s.is_empty() && s != &alias);

            let status = match conn {
                Some(c) if c.connected => BufferSwitcherHostStatus::Connected,
                Some(c) if c.last_error.is_none() => BufferSwitcherHostStatus::Connecting,
                _ => BufferSwitcherHostStatus::Offline,
            };

            let mut rows = Vec::new();
            let mut seen_remote_ids: HashSet<u64> = HashSet::new();

            if let Some(c) = conn
                && c.connected
            {
                let mut buffers = c.remote_buffers.clone();
                buffers.sort_by_key(|b| b.buf_id);
                for summary in buffers {
                    seen_remote_ids.insert(summary.buf_id);
                    if !show_special && is_special_remote_summary(&summary) {
                        continue;
                    }
                    if matches_filter(&alias, host_sub.as_deref(), &summary.name) {
                        let is_active = active_remote.is_some_and(|(a, bid, rname)| {
                            a == alias && (bid == summary.buf_id || rname == summary.name)
                        });
                        let icon = self.tab_icon_for_remote_summary(&summary);
                        let action = BufferSwitcherRowAction::OpenRemote {
                            alias: alias.clone(),
                            remote_name: summary.name.clone(),
                        };
                        let sel_idx = actions.len();
                        actions.push(action.clone());
                        rows.push(BufferSwitcherRow {
                            label: summary.name.into(),
                            icon: Some(icon),
                            dimmed: false,
                            modified: summary.modified,
                            active: is_active,
                            selectable_index: Some(sel_idx),
                            action: Some(action),
                        });
                    }
                }
            }

            // Include any locally-open proxy buffers for this host that were
            // not already listed above (e.g. while the host is reconnecting/offline).
            if let Some(proxy_docs) = remote_docs_by_host.get(&alias) {
                for doc in proxy_docs {
                    let Some(remote) = doc.remote.as_deref() else {
                        continue;
                    };
                    if seen_remote_ids.contains(&remote.remote_buf_id) {
                        continue;
                    }
                    if !show_special && is_special_doc(doc) {
                        continue;
                    }
                    if matches_filter(&alias, host_sub.as_deref(), &remote.remote_name) {
                        let action = BufferSwitcherRowAction::SwitchLocalProxy(doc.name.clone());
                        let sel_idx = actions.len();
                        actions.push(action.clone());
                        rows.push(BufferSwitcherRow {
                            label: remote.remote_name.clone().into(),
                            icon: Some(self.tab_icon_for_doc(doc)),
                            dimmed: remote.disconnected
                                || status != BufferSwitcherHostStatus::Connected,
                            modified: doc.modified,
                            active: doc.id == self.active.id,
                            selectable_index: Some(sel_idx),
                            action: Some(action),
                        });
                    }
                }
            }

            if rows.is_empty() {
                match status {
                    BufferSwitcherHostStatus::Connected => {
                        if !filtering {
                            rows.push(BufferSwitcherRow {
                                label: SharedString::from("No shared buffers"),
                                icon: None,
                                dimmed: true,
                                modified: false,
                                active: false,
                                selectable_index: None,
                                action: None,
                            });
                        }
                    }
                    BufferSwitcherHostStatus::Connecting => {
                        if matches_filter(&alias, host_sub.as_deref(), "Connecting") {
                            rows.push(BufferSwitcherRow {
                                label: SharedString::from("Connecting…"),
                                icon: None,
                                dimmed: true,
                                modified: false,
                                active: false,
                                selectable_index: None,
                                action: None,
                            });
                        }
                    }
                    BufferSwitcherHostStatus::Offline => {
                        if matches_filter(&alias, host_sub.as_deref(), "Offline") {
                            if let Some(url) = url_opt {
                                let action = BufferSwitcherRowAction::ConnectHost {
                                    alias: alias.clone(),
                                    url: url.to_string(),
                                    token: saved.and_then(|s| s.token.clone()),
                                    fingerprint: saved.and_then(|s| s.cert_fingerprint.clone()),
                                };
                                let sel_idx = actions.len();
                                actions.push(action.clone());
                                rows.push(BufferSwitcherRow {
                                    label: SharedString::from("Offline"),
                                    icon: None,
                                    dimmed: true,
                                    modified: false,
                                    active: false,
                                    selectable_index: Some(sel_idx),
                                    action: Some(action),
                                });
                            } else {
                                rows.push(BufferSwitcherRow {
                                    label: SharedString::from("Offline"),
                                    icon: None,
                                    dimmed: true,
                                    modified: false,
                                    active: false,
                                    selectable_index: None,
                                    action: None,
                                });
                            }
                        }
                    }
                    BufferSwitcherHostStatus::Local => {}
                }
            }

            if !rows.is_empty() {
                groups.push(BufferSwitcherGroup {
                    host_alias: Some(alias.clone()),
                    label: alias.into(),
                    subtitle: host_sub.map(SharedString::from),
                    status,
                    rows,
                });
            }
        }

        (groups, actions)
    }

    /// Render snapshot of the title-bar workspace/buffer switcher pill + popover.
    ///
    /// The trigger pill displays the active host/workspace ("This Mac" / "This PC"
    /// / "This Computer" when a local buffer is active, or the remote host alias
    /// plus optional host subtitle when a remote host buffer is active). Individual
    /// buffers for that host appear as pill tabs to the right (see [`Self::titlebar_tabs`]).
    pub fn buffer_switcher_view(&self, max_viewport_height: f32) -> BufferSwitcherView {
        let max_viewport_height = max_viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT);
        self.buffer_switcher_max_viewport_height
            .set(max_viewport_height);

        let (trigger_label, trigger_subtitle, trigger_remote) =
            if let Some(remote) = self.active.remote.as_deref() {
                let host_sub = self
                    .multiplexer_clients
                    .connections
                    .get(&remote.host_alias)
                    .map(|c| host_display_from_url(&c.url))
                    .or_else(|| {
                        self.buffer_switcher
                            .saved_hosts
                            .iter()
                            .find(|h| h.alias == remote.host_alias)
                            .map(|h| host_display_from_url(&h.url))
                    })
                    .filter(|s| !s.is_empty() && s != &remote.host_alias);
                (
                    SharedString::from(remote.host_alias.clone()),
                    host_sub.map(SharedString::from),
                    true,
                )
            } else {
                (SharedString::from(local_computer_label()), None, false)
            };

        if !self.buffer_switcher.open {
            return BufferSwitcherView {
                trigger_label,
                trigger_subtitle,
                trigger_remote,
                open: false,
                show_special_buffers: self.buffer_switcher.show_special_buffers,
                filter: String::new(),
                cursor: 0,
                selected: None,
                groups: Vec::new(),
                content_height: 0.0,
                max_viewport_height,
                scroll_offset: 0.0,
            };
        }

        let (groups, actions) = self.buffer_switcher_groups();
        let (content_height, _spans) = buffer_switcher_layout(&groups);
        let max_scroll = buffer_switcher_max_scroll(content_height, max_viewport_height);
        let selected = if actions.is_empty() {
            None
        } else {
            self.buffer_switcher
                .selected
                .map(|s| s.min(actions.len() - 1))
        };

        BufferSwitcherView {
            trigger_label,
            trigger_subtitle,
            trigger_remote,
            open: true,
            show_special_buffers: self.buffer_switcher.show_special_buffers,
            filter: self.buffer_switcher.filter.clone(),
            cursor: self
                .buffer_switcher
                .cursor
                .min(self.buffer_switcher.filter.chars().count()),
            selected,
            groups,
            content_height,
            max_viewport_height,
            scroll_offset: self.buffer_switcher.scroll_offset.clamp(0.0, max_scroll),
        }
    }

    /// Directory associated with `doc` (terminal CWD or file's parent directory).
    fn doc_directory(&self, doc: &Document) -> Option<std::path::PathBuf> {
        if buffers::is_terminal_doc(doc)
            && doc.remote.is_none()
            && let Some(cwd) = self
                .terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .and_then(|t| t.cwd.clone())
        {
            return Some(cwd);
        }
        doc.path
            .as_deref()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
    }

    /// Whether `doc` currently has an active running command or subprocess.
    fn doc_is_running(&self, doc: &Document) -> bool {
        if buffers::is_terminal_doc(doc) && doc.remote.is_none() {
            return self
                .terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .is_some_and(|t| {
                    !t.exited
                        && (t.command_running
                            || !t.is_shell_launch
                            || crate::terminal_name::format_foreground_command(&t.foreground_args)
                                .is_some())
                });
        }
        self.has_running_process_for_buffer(&doc.name)
    }

    /// Build a hover-popover entry for `doc`.
    fn tab_buffer_item_for_doc(
        &self,
        doc: &Document,
        active: bool,
        pane_id: Option<usize>,
    ) -> TitlebarTabBufferItem {
        let icon = self.tab_icon_for_doc(doc);
        let display_name = doc
            .remote
            .as_deref()
            .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
        TitlebarTabBufferItem {
            title: SharedString::from(display_name.to_string()),
            icon,
            active,
            running: self.doc_is_running(doc),
            pane_id,
        }
    }

    /// Ordered workspace / buffer pill tabs for the currently active host:
    /// - When a local buffer is selected, each multi-panel workspace collapses
    ///   all of its panels into one workspace tab (with stacked tilted icons in
    ///   pane-creation order and a hover popover listing every panel). Single-pane
    ///   workspaces and any unattached non-special local buffers appear stably
    ///   alongside them.
    /// - When a remote host buffer is selected, returns only that remote host's
    ///   buffers (connected host's shared buffers ordered by `buf_id`, plus any
    ///   locally-open proxy buffers for that host not already listed).
    pub fn titlebar_tabs(&self) -> Vec<TitlebarTab> {
        let show_special = self.buffer_switcher.show_special_buffers;
        if let Some(active_remote) = self.active.remote.as_deref() {
            let alias = &active_remote.host_alias;
            let conn = self.multiplexer_clients.connections.get(alias);
            let connected = conn.is_some_and(|c| c.connected);
            let mut tabs = Vec::new();
            let mut seen_remote_ids: HashSet<u64> = HashSet::new();

            if let Some(c) = conn
                && c.connected
            {
                let mut buffers = c.remote_buffers.clone();
                buffers.sort_by_key(|b| b.buf_id);
                for summary in buffers {
                    seen_remote_ids.insert(summary.buf_id);
                    if !show_special && is_special_remote_summary(&summary) {
                        continue;
                    }
                    let icon = self.tab_icon_for_remote_summary(&summary);
                    let is_active = active_remote.remote_buf_id == summary.buf_id
                        || active_remote.remote_name == summary.name;
                    let item = TitlebarTabBufferItem {
                        title: SharedString::from(summary.name.clone()),
                        icon,
                        active: is_active,
                        running: false,
                        pane_id: None,
                    };
                    tabs.push(TitlebarTab {
                        label: summary.name.clone().into(),
                        subtitle: None,
                        icon,
                        icons: vec![icon],
                        buffers: vec![item],
                        active: is_active,
                        modified: summary.modified,
                        dimmed: false,
                        target: TitlebarTabTarget::Remote {
                            alias: alias.clone(),
                            buf_id: summary.buf_id,
                            remote_name: summary.name,
                        },
                    });
                }
            }

            let mut proxy_docs: Vec<&Document> = self
                .docs()
                .filter(|d| {
                    (show_special || !is_special_doc(d))
                        && d.remote.as_deref().is_some_and(|r| {
                            r.host_alias == *alias && !seen_remote_ids.contains(&r.remote_buf_id)
                        })
                })
                .collect();
            proxy_docs.sort_by_key(|d| d.id);
            for doc in proxy_docs {
                let Some(remote) = doc.remote.as_deref() else {
                    continue;
                };
                let icon = self.tab_icon_for_doc(doc);
                let is_active = doc.id == self.active.id;
                let item = self.tab_buffer_item_for_doc(doc, is_active, None);
                tabs.push(TitlebarTab {
                    label: remote.remote_name.clone().into(),
                    subtitle: None,
                    icon,
                    icons: vec![icon],
                    buffers: vec![item],
                    active: is_active,
                    modified: doc.modified,
                    dimmed: remote.disconnected || !connected,
                    target: TitlebarTabTarget::LocalProxy {
                        full_name: doc.name.clone(),
                        remote_name: remote.remote_name.clone(),
                    },
                });
            }

            tabs
        } else {
            // Simple single-workspace, single-pane mode: preserve stable
            // document-id ordering across open local buffers so switching
            // buffers without splits never reorders tabs.
            let single_pane_single_ws = self.workspace_tabs.len() == 1 && self.panes.len() == 1;
            if single_pane_single_ws {
                let mut local_docs: Vec<&Document> = self
                    .docs()
                    .filter(|d| d.remote.is_none() && (show_special || !is_special_doc(d)))
                    .collect();
                local_docs.sort_by_key(|d| d.id);
                return local_docs
                    .into_iter()
                    .map(|doc| {
                        let icon = self.tab_icon_for_doc(doc);
                        let is_active = doc.id == self.active.id;
                        let item = self.tab_buffer_item_for_doc(doc, is_active, None);
                        TitlebarTab {
                            label: doc.name.clone().into(),
                            subtitle: None,
                            icon,
                            icons: vec![icon],
                            buffers: vec![item],
                            active: is_active,
                            modified: doc.modified,
                            dimmed: false,
                            target: TitlebarTabTarget::Local {
                                name: doc.name.clone(),
                            },
                        }
                    })
                    .collect();
            }

            // Multi-panel workspace or multi-workspace mode: each workspace tab
            // represents all panels in its view (collapsed stacked tilted icons
            // in pane-open order + hover popover listing every panel).
            let mut tabs = Vec::new();

            for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
                let is_active_ws = ws_idx == self.active_workspace_idx;
                let (panes_slice, selected_pane) = if is_active_ws {
                    (&self.panes, self.selected_pane)
                } else {
                    (&ws.panes, ws.selected_pane)
                };
                if panes_slice.is_empty() {
                    continue;
                }
                let mut ordered_panes: Vec<&Pane> = panes_slice.iter().collect();
                ordered_panes.sort_by_key(|p| p.id);

                let mut icons = Vec::with_capacity(ordered_panes.len());
                let mut items = Vec::with_capacity(ordered_panes.len());
                let mut any_modified = false;
                let mut any_non_special = false;
                let mut first_dir: Option<std::path::PathBuf> = None;

                for pane in &ordered_panes {
                    let doc = self.doc_by_name(&pane.buffer).unwrap_or(&self.active);
                    if !is_special_doc(doc) {
                        any_non_special = true;
                    }
                    if doc.modified {
                        any_modified = true;
                    }
                    if first_dir.is_none() {
                        first_dir = self.doc_directory(doc);
                    }
                    let icon = self.tab_icon_for_doc(doc);
                    icons.push(icon);
                    items.push(self.tab_buffer_item_for_doc(
                        doc,
                        pane.id == selected_pane,
                        Some(pane.id),
                    ));
                }

                if self.workspace_tabs.len() == 1
                    && ordered_panes.len() == 1
                    && !show_special
                    && !any_non_special
                {
                    continue;
                }

                let primary_icon = icons.first().copied().unwrap_or(TabIcon::File);
                let first_doc = self
                    .doc_by_name(&ordered_panes[0].buffer)
                    .unwrap_or(&self.active);
                let (label, subtitle) = if ordered_panes.len() >= 2 {
                    if let Some(dir) = &first_dir {
                        let folder = dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| first_doc.name.clone());
                        (
                            SharedString::from(folder),
                            Some(SharedString::from(shorten_home_path(dir))),
                        )
                    } else {
                        (
                            SharedString::from(first_doc.name.clone()),
                            Some(SharedString::from(format!(
                                "{} panels",
                                ordered_panes.len()
                            ))),
                        )
                    }
                } else {
                    (SharedString::from(first_doc.name.clone()), None)
                };

                tabs.push(TitlebarTab {
                    label,
                    subtitle,
                    icon: primary_icon,
                    icons,
                    buffers: items,
                    active: is_active_ws,
                    modified: any_modified,
                    dimmed: false,
                    target: TitlebarTabTarget::Workspace { id: ws.id },
                });
            }

            tabs
        }
    }

    /// Activate (switch to / open) the workspace or buffer represented by a
    /// title-bar pill tab.
    pub fn titlebar_tab_activate(&mut self, target: &TitlebarTabTarget, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        match target {
            TitlebarTabTarget::Workspace { id } => {
                self.switch_workspace_tab(*id, cx);
            }
            TitlebarTabTarget::Local { name }
            | TitlebarTabTarget::LocalProxy {
                full_name: name, ..
            } => {
                self.switch_to_buffer(name, cx);
            }
            TitlebarTabTarget::Remote {
                alias, remote_name, ..
            } => {
                self.multiplexer_open_remote_buffer(alias, remote_name, cx);
            }
        }
    }

    /// Close a title-bar pill tab (via its hover close button or middle-click).
    /// Workspace tabs close the workspace; local buffers, offline proxy views,
    /// and connected remote host buffers prompt for confirmation when modified
    /// before closing.
    pub fn titlebar_tab_close(&mut self, target: &TitlebarTabTarget, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        match target {
            TitlebarTabTarget::Workspace { id } => {
                self.close_workspace_tab(*id, cx);
            }
            TitlebarTabTarget::Local { name }
            | TitlebarTabTarget::LocalProxy {
                full_name: name, ..
            } => {
                self.kill_buffer_named_confirming(name, cx);
            }
            TitlebarTabTarget::Remote {
                alias,
                buf_id,
                remote_name,
            } => {
                let full_name =
                    crate::editor::multiplexer_client::remote_buffer_name(alias, remote_name);
                let remote_modified = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .and_then(|c| c.remote_buffers.iter().find(|b| b.buf_id == *buf_id))
                    .is_some_and(|b| {
                        b.modified && b.kind != crate::multiplexer::BufferKind::Terminal
                    });
                let local_needs_confirm = self
                    .doc(&full_name)
                    .is_some_and(buffers::doc_needs_kill_confirm);
                if remote_modified || local_needs_confirm {
                    self.open_confirm(
                        &format!("Buffer {full_name} modified; kill on host anyway?"),
                        PendingAction::KillRemoteBuffer {
                            alias: alias.clone(),
                            buf_id: *buf_id,
                            full_name,
                        },
                        cx,
                    );
                } else {
                    self.multiplexer_kill_remote_buffer(alias, *buf_id, &full_name, cx);
                }
            }
        }
    }

    /// Open a right-click context menu for a title-bar buffer pill tab, anchored
    /// at window coordinate `position`.
    pub fn titlebar_tab_open_context_menu(
        &mut self,
        target: &TitlebarTabTarget,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.buffer_switcher_fold();
        let ctx_target = match target {
            TitlebarTabTarget::Workspace { id } => {
                let buf_name = self
                    .workspace_tabs
                    .iter()
                    .enumerate()
                    .find(|(_, w)| w.id == *id)
                    .and_then(|(idx, w)| {
                        let (panes, sel) = if idx == self.active_workspace_idx {
                            (&self.panes, self.selected_pane)
                        } else {
                            (&w.panes, w.selected_pane)
                        };
                        panes
                            .iter()
                            .find(|p| p.id == sel)
                            .or_else(|| panes.first())
                            .map(|p| p.buffer.clone())
                    });
                buf_name.and_then(|n| self.local_buffer_context_target(&n))
            }
            TitlebarTabTarget::Local { name } => self.local_buffer_context_target(name),
            TitlebarTabTarget::Remote {
                alias, remote_name, ..
            } => self.remote_buffer_context_target(alias, remote_name),
            TitlebarTabTarget::LocalProxy {
                full_name,
                remote_name,
            } => Some(context_menu::BufferSwitcherContextTarget::LocalProxy {
                full_name: full_name.clone(),
                remote_name: remote_name.clone(),
            }),
        };
        if let Some(ctx_target) = ctx_target {
            self.open_buffer_switcher_context_menu(position, ctx_target, cx);
        }
    }

    fn local_buffer_context_target(
        &self,
        name: &str,
    ) -> Option<context_menu::BufferSwitcherContextTarget> {
        let doc = self.doc_by_name(name)?;
        let other_local_count = self
            .docs()
            .filter(|d| d.remote.is_none() && d.name != name)
            .count();
        Some(context_menu::BufferSwitcherContextTarget::Local {
            name: doc.name.clone(),
            path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            modified: doc.modified,
            read_only: doc.read_only,
            can_toggle_read_only: doc.special.is_none() && doc.grid.is_none(),
            is_active: doc.id == self.active.id,
            other_local_count,
        })
    }

    fn remote_buffer_context_target(
        &self,
        alias: &str,
        remote_name: &str,
    ) -> Option<context_menu::BufferSwitcherContextTarget> {
        let conn = self.multiplexer_clients.connections.get(alias)?;
        let summary = conn.remote_buffers.iter().find(|b| b.name == remote_name)?;
        let full_name = crate::editor::multiplexer_client::remote_buffer_name(alias, &summary.name);
        Some(context_menu::BufferSwitcherContextTarget::Remote {
            alias: alias.to_string(),
            buf_id: summary.buf_id,
            remote_name: summary.name.clone(),
            path: summary.path.clone(),
            modified: summary.modified,
            is_open_locally: self.has_buffer(&full_name),
        })
    }

    /// Switch to the host represented by a section header in the workspace
    /// switcher (`None` = local computer, `Some(alias)` = remote host).
    pub fn buffer_switcher_select_host(
        &mut self,
        host_alias: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        let show_special = self.buffer_switcher.show_special_buffers;
        match host_alias {
            None => {
                let local_name = if self.active.remote.is_some() {
                    self.docs()
                        .find(|d| d.remote.is_none() && (show_special || !is_special_doc(d)))
                        .or_else(|| self.docs().find(|d| d.remote.is_none()))
                        .map(|d| d.name.clone())
                } else {
                    None
                };
                if let Some(name) = local_name {
                    self.switch_to_buffer(&name, cx);
                } else {
                    cx.notify();
                }
            }
            Some(alias) => {
                let conn_connected = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .is_some_and(|c| c.connected);
                if conn_connected {
                    // Prefer the most recently visited visible proxy buffer for this host.
                    let existing_proxy = self
                        .docs()
                        .find_map(|d| {
                            let r = d.remote.as_deref()?;
                            (r.host_alias == alias && (show_special || !is_special_doc(d)))
                                .then(|| d.name.clone())
                        })
                        .or_else(|| {
                            self.docs().find_map(|d| {
                                let r = d.remote.as_deref()?;
                                (r.host_alias == alias).then(|| d.name.clone())
                            })
                        });
                    if let Some(full_name) = existing_proxy {
                        self.switch_to_buffer(&full_name, cx);
                        return;
                    }
                    let first_remote =
                        self.multiplexer_clients
                            .connections
                            .get(alias)
                            .and_then(|c| {
                                c.remote_buffers
                                    .iter()
                                    .filter(|b| show_special || !is_special_remote_summary(b))
                                    .min_by_key(|b| b.buf_id)
                                    .or_else(|| c.remote_buffers.iter().min_by_key(|b| b.buf_id))
                                    .map(|b| b.name.clone())
                            });
                    if let Some(remote_name) = first_remote {
                        self.multiplexer_open_remote_buffer(alias, &remote_name, cx);
                    } else {
                        cx.notify();
                    }
                } else {
                    // Offline host: initiate reconnect if we know its URL, else switch to a local proxy.
                    let saved = self
                        .buffer_switcher
                        .saved_hosts
                        .iter()
                        .find(|h| h.alias == alias)
                        .cloned();
                    let conn_url = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .map(|c| c.url.clone());
                    if let Some(url) = conn_url.or_else(|| saved.as_ref().map(|s| s.url.clone())) {
                        self.multiplexer_connect(
                            alias.to_string(),
                            url,
                            saved.as_ref().and_then(|s| s.token.clone()),
                            saved.as_ref().and_then(|s| s.cert_fingerprint.clone()),
                            false,
                            cx,
                        );
                    } else {
                        let proxy_name = self.docs().find_map(|d| {
                            let r = d.remote.as_deref()?;
                            (r.host_alias == alias).then(|| d.name.clone())
                        });
                        if let Some(full_name) = proxy_name {
                            self.switch_to_buffer(&full_name, cx);
                        } else {
                            cx.notify();
                        }
                    }
                }
            }
        }
    }

    /// Toggle the title-bar workspace/buffer switcher popover. When opening,
    /// refreshes saved hosts and scrolls the active buffer into view if it
    /// sits below the fold.
    pub fn buffer_switcher_toggle(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        let opening = !self.buffer_switcher.open;
        self.buffer_switcher_fold();
        if opening {
            self.buffer_switcher_refresh_saved_hosts();
            self.buffer_switcher.open = true;
            let viewport_h = self
                .buffer_switcher_max_viewport_height
                .get()
                .max(BUFFER_SWITCHER_ROW_HEIGHT);
            let (groups, _) = self.buffer_switcher_groups();
            let (content_height, spans) = buffer_switcher_layout(&groups);
            let max_scroll = buffer_switcher_max_scroll(content_height, viewport_h);
            if let Some(active_span) = spans.iter().find(|s| s.active)
                && active_span.row_bottom > viewport_h
            {
                self.buffer_switcher.scroll_offset =
                    (active_span.row_bottom - viewport_h).min(max_scroll);
            }
        }
        cx.notify();
    }

    /// Scroll the open buffer switcher vertically by `delta_y` pixels (negative
    /// scrolls down, matching `ScrollWheelEvent::delta`).
    pub fn buffer_switcher_scroll(
        &mut self,
        delta_y: f32,
        max_viewport_height: f32,
        cx: &mut Context<Self>,
    ) {
        let max_viewport_height = max_viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT);
        self.buffer_switcher_max_viewport_height
            .set(max_viewport_height);
        if !self.buffer_switcher.open {
            return;
        }
        let (groups, _) = self.buffer_switcher_groups();
        let (content_height, _) = buffer_switcher_layout(&groups);
        let max_scroll = buffer_switcher_max_scroll(content_height, max_viewport_height);
        let next = (self.buffer_switcher.scroll_offset - delta_y).clamp(0.0, max_scroll);
        if (next - self.buffer_switcher.scroll_offset).abs() > f32::EPSILON {
            self.buffer_switcher.scroll_offset = next;
            cx.notify();
        }
    }

    /// Activate the selectable row at `sel_index` (from the current filtered
    /// view): close the popover and switch/open/connect as appropriate.
    pub fn buffer_switcher_activate(&mut self, sel_index: usize, cx: &mut Context<Self>) {
        self.context_menu = None;
        let (_, actions) = self.buffer_switcher_groups();
        let Some(action) = actions.get(sel_index).cloned() else {
            return;
        };
        self.buffer_switcher_fold();
        cx.notify();
        match action {
            BufferSwitcherRowAction::SwitchLocal(name)
            | BufferSwitcherRowAction::SwitchLocalProxy(name) => {
                self.switch_to_buffer(&name, cx);
            }
            BufferSwitcherRowAction::OpenRemote { alias, remote_name } => {
                self.multiplexer_open_remote_buffer(&alias, &remote_name, cx);
            }
            BufferSwitcherRowAction::ConnectHost {
                alias,
                url,
                token,
                fingerprint,
            } => {
                self.multiplexer_connect(alias, url, token, fingerprint, false, cx);
            }
        }
    }

    /// Open a right-click context menu for the selectable buffer switcher row
    /// at `sel_index`, anchored at window coordinate `position`.
    pub fn buffer_switcher_open_context_menu(
        &mut self,
        sel_index: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (_, actions) = self.buffer_switcher_groups();
        let Some(action) = actions.get(sel_index).cloned() else {
            return;
        };
        let target = match action {
            BufferSwitcherRowAction::SwitchLocal(name) => self.local_buffer_context_target(&name),
            BufferSwitcherRowAction::OpenRemote { alias, remote_name } => {
                self.remote_buffer_context_target(&alias, &remote_name)
            }
            BufferSwitcherRowAction::SwitchLocalProxy(full_name) => {
                let remote_name = self
                    .doc_by_name(&full_name)
                    .and_then(|d| d.remote.as_deref())
                    .map(|r| r.remote_name.clone())
                    .unwrap_or_else(|| full_name.clone());
                Some(context_menu::BufferSwitcherContextTarget::LocalProxy {
                    full_name,
                    remote_name,
                })
            }
            BufferSwitcherRowAction::ConnectHost {
                alias,
                url,
                token,
                fingerprint,
            } => Some(context_menu::BufferSwitcherContextTarget::OfflineHost {
                alias,
                url,
                token,
                fingerprint,
            }),
        };
        if let Some(target) = target {
            self.open_buffer_switcher_context_menu(position, target, cx);
        }
    }

    /// Create a fresh local buffer from the buffer switcher's header button.
    pub fn buffer_switcher_new_buffer(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        self.new_empty_buffer(cx);
    }

    /// Toggle whether special buffers (`*scratch*`, `*Messages*`, `*magit*`,
    /// etc.) are shown in the title-bar tab strip and workspace dropdown.
    /// Keeps the dropdown open so the user immediately sees the updated list.
    pub fn buffer_switcher_toggle_special_buffers(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher.show_special_buffers = !self.buffer_switcher.show_special_buffers;
        self.buffer_switcher.selected = None;
        self.buffer_switcher.scroll_offset = 0.0;
        cx.notify();
    }

    /// Trigger the "Add Remote Host…" flow from the buffer switcher footer to
    /// add or pair a new remote multiplexer server.
    pub fn buffer_switcher_add_remote_host(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        cx.notify();
        self.script.dispatch_action("multiplexer-attach", None);
    }

    /// Byte offset of char index `cursor` in `filter` (caret ops are
    /// char-indexed; `String` mutation wants bytes).
    fn filter_byte_at(filter: &str, cursor: usize) -> usize {
        filter
            .char_indices()
            .nth(cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(filter.len())
    }

    /// Whether the title-bar workspace/buffer switcher popover is currently
    /// unfolded (and thus modal: editing keys belong to its search field).
    pub(super) fn titlebar_dropdown_open(&self) -> bool {
        self.buffer_switcher.open
    }

    /// Fold the open workspace/buffer switcher without selecting (backdrop
    /// click, Escape, C-g).
    pub fn titlebar_dropdown_close(&mut self, cx: &mut Context<Self>) {
        let mut changed = self.context_menu.take().is_some();
        if self.buffer_switcher.open {
            self.buffer_switcher_fold();
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Typed text while the buffer switcher is open (routed from the IME).
    pub(super) fn titlebar_dropdown_input(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        let at = Self::filter_byte_at(&self.buffer_switcher.filter, self.buffer_switcher.cursor);
        self.buffer_switcher.filter.insert_str(at, text);
        self.buffer_switcher.cursor += text.chars().count();
        self.buffer_switcher.selected = None;
        self.buffer_switcher.scroll_offset = 0.0;
        cx.notify();
    }

    /// Backspace in the filter field: delete the char before the caret.
    pub(super) fn titlebar_dropdown_backspace(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open && self.buffer_switcher.cursor > 0 {
            self.buffer_switcher.cursor -= 1;
            let at =
                Self::filter_byte_at(&self.buffer_switcher.filter, self.buffer_switcher.cursor);
            self.buffer_switcher.filter.remove(at);
            self.buffer_switcher.selected = None;
            self.buffer_switcher.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Forward delete in the filter field: delete the char under the caret.
    pub(super) fn titlebar_dropdown_delete(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open
            && self.buffer_switcher.cursor < self.buffer_switcher.filter.chars().count()
        {
            let at =
                Self::filter_byte_at(&self.buffer_switcher.filter, self.buffer_switcher.cursor);
            self.buffer_switcher.filter.remove(at);
            self.buffer_switcher.selected = None;
            self.buffer_switcher.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Move the filter-field caret by `delta` chars (Left/Right), clamped.
    pub(super) fn titlebar_dropdown_cursor_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        let max = self.buffer_switcher.filter.chars().count();
        self.buffer_switcher.cursor = self
            .buffer_switcher
            .cursor
            .min(max)
            .saturating_add_signed(delta)
            .min(max);
        cx.notify();
    }

    /// Place the filter-field caret at char index `pos`, clamped to the text.
    pub fn titlebar_dropdown_cursor_set(&mut self, pos: usize, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        self.buffer_switcher.cursor = pos.min(self.buffer_switcher.filter.chars().count());
        cx.notify();
    }

    /// Move the keyboard selection by `delta` within the filtered rows,
    /// scrolling to keep the selected row in view.
    pub(super) fn titlebar_dropdown_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        let viewport_h = self
            .buffer_switcher_max_viewport_height
            .get()
            .max(BUFFER_SWITCHER_ROW_HEIGHT);
        let (groups, _) = self.buffer_switcher_groups();
        let (content_height, spans) = buffer_switcher_layout(&groups);
        if spans.is_empty() {
            return;
        }
        let max = spans.len() - 1;
        let next = match self.buffer_switcher.selected {
            None => 0,
            Some(s) => s.min(max).saturating_add_signed(delta).min(max),
        };
        self.buffer_switcher.selected = Some(next);
        let max_scroll = buffer_switcher_max_scroll(content_height, viewport_h);
        let span = spans[next];
        let mut scroll = self.buffer_switcher.scroll_offset.clamp(0.0, max_scroll);
        let target_top = if span.is_first_in_group {
            span.header_top
        } else {
            span.row_top
        };
        if target_top < scroll {
            scroll = target_top;
        } else if span.row_bottom > scroll + viewport_h {
            scroll = (span.row_bottom - viewport_h).min(max_scroll);
        }
        self.buffer_switcher.scroll_offset = scroll;
        cx.notify();
    }

    /// Enter: pick the keyboard-selected row, or — with no selection but a
    /// non-empty filter — the top match.
    pub(super) fn titlebar_dropdown_select_current(&mut self, cx: &mut Context<Self>) {
        if !self.buffer_switcher.open {
            return;
        }
        let (_, actions) = self.buffer_switcher_groups();
        if actions.is_empty() {
            return;
        }
        let target = match self.buffer_switcher.selected {
            Some(s) => Some(s.min(actions.len() - 1)),
            None if !self.buffer_switcher.filter.is_empty() => Some(0),
            None => None,
        };
        if let Some(sel_index) = target {
            self.buffer_switcher_activate(sel_index, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, point, px};

    use super::*;

    fn add_connected_host(
        e: &mut Editor,
        conn_id: u64,
        alias: &str,
        url: &str,
        buffers: Vec<(u64, &str, bool)>,
    ) {
        let handle = crate::multiplexer::client::MultiplexerClientHandle::closed_for_test();
        e.multiplexer_clients.connections.insert(
            alias.into(),
            crate::editor::multiplexer_client::MultiplexerHostConnection {
                conn_id,
                alias: alias.into(),
                url: url.into(),
                handle,
                client_id: conn_id,
                last_session_id: None,
                session: None,
                remote_buffers: buffers
                    .into_iter()
                    .map(
                        |(buf_id, name, modified)| crate::multiplexer::protocol::BufferSummary {
                            buf_id,
                            name: name.into(),
                            kind: crate::multiplexer::BufferKind::Text,
                            major_mode: "fundamental".into(),
                            path: None,
                            modified,
                            read_only: false,
                            rev: 1,
                            special_mode: None,
                            size_hint: 0,
                        },
                    )
                    .collect(),
                connected: true,
                last_error: None,
            },
        );
    }

    fn make_remote_proxy(alias: &str, buf_id: u64, remote_name: &str) -> Document {
        let mut doc = make_document(format!("{alias}:{remote_name}"), None, "");
        doc.remote = Some(Box::new(
            crate::editor::multiplexer_client::RemoteDocHandle {
                host_alias: alias.into(),
                remote_buf_id: buf_id,
                remote_name: remote_name.into(),
                kind: crate::multiplexer::BufferKind::Text,
                rev: 1,
                inflight: None,
                pending: Vec::new(),
                remote_peers: Vec::new(),
                disconnected: false,
                suppress_send: false,
            },
        ));
        doc
    }

    #[test]
    fn buffer_switcher_viewport_height_caps_and_adapts() {
        let top = 38.0;
        assert_eq!(
            buffer_switcher_max_viewport_height(900.0, top),
            BUFFER_SWITCHER_MAX_HEIGHT
        );
        // Short window shrinks smoothly below BUFFER_SWITCHER_MAX_HEIGHT.
        let short = buffer_switcher_max_viewport_height(320.0, top);
        assert!(short < BUFFER_SWITCHER_MAX_HEIGHT);
        assert!(short >= BUFFER_SWITCHER_ROW_HEIGHT);
        // Tiny window never drops below one row.
        assert_eq!(
            buffer_switcher_max_viewport_height(100.0, top),
            BUFFER_SWITCHER_ROW_HEIGHT
        );
        assert_eq!(
            host_display_from_url("https://kyles-mac-mini-rex.tail5582f.ts.net/"),
            "kyles-mac-mini-rex.tail5582f.ts.net"
        );
        assert_eq!(
            host_display_from_url("https://100.82.31.4:7820/ws"),
            "100.82.31.4:7820"
        );
    }

    #[gpui::test]
    fn buffer_switcher_lists_local_remote_and_scrolls(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Create 14 local buffers so the list exceeds BUFFER_SWITCHER_MAX_HEIGHT.
            for i in 0..14 {
                let name = format!("buf-{i:02}.rs");
                e.switch_to_doc(make_document(name, None, ""));
            }
            // Add a saved offline remote host in the test sandbox.
            crate::multiplexer::config::upsert_host(
                &multiplexer_state_dir(),
                SavedHost {
                    alias: "workstation".into(),
                    url: "https://workstation.tailnet.ts.net".into(),
                    cert_fingerprint: None,
                    token: None,
                },
            )
            .unwrap();

            // Closed view carries the active local host label on the workspace trigger.
            let closed = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(!closed.open);
            assert_eq!(closed.trigger_label.as_ref(), local_computer_label());
            assert!(!closed.trigger_remote);
            assert!(closed.trigger_subtitle.is_none());

            // Opening scrolls the active last buffer into view and includes local + remote groups.
            e.buffer_switcher_toggle(cx);
            assert!(e.titlebar_dropdown_open());
            let open = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(open.open);
            assert!(open.content_height > open.max_viewport_height);
            assert!(open.scroll_offset > 0.0);
            assert_eq!(open.groups.len(), 2);
            assert_eq!(open.groups[0].label.as_ref(), local_computer_label());
            assert_eq!(open.groups[0].status, BufferSwitcherHostStatus::Local);
            // 14 created normal buffers (*scratch* is hidden by default).
            assert_eq!(open.groups[0].rows.len(), 14);
            assert_eq!(open.groups[1].label.as_ref(), "workstation");
            assert_eq!(open.groups[1].status, BufferSwitcherHostStatus::Offline);
            assert_eq!(open.groups[1].rows[0].label.as_ref(), "Offline");
            assert!(matches!(
                open.groups[1].rows[0].action,
                Some(BufferSwitcherRowAction::ConnectHost { ref alias, .. }) if alias == "workstation"
            ));

            // Wheel scroll to top and bottom clamps cleanly.
            e.buffer_switcher_scroll(10_000.0, BUFFER_SWITCHER_MAX_HEIGHT, cx);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT).scroll_offset,
                0.0
            );
            e.buffer_switcher_scroll(-10_000.0, BUFFER_SWITCHER_MAX_HEIGHT, cx);
            let at_bottom = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(
                (at_bottom.scroll_offset
                    - (at_bottom.content_height - at_bottom.max_viewport_height))
                    .abs()
                    < 0.01
            );

            // Filtering narrows across both buffer names and remote host names.
            e.titlebar_dropdown_input("workstation", cx);
            let filtered = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(filtered.groups.len(), 1);
            assert_eq!(filtered.groups[0].label.as_ref(), "workstation");
            assert_eq!(filtered.scroll_offset, 0.0);

            // Clear filter, filter to buf-02, press Enter to switch to it.
            e.titlebar_dropdown_close(cx);
            assert!(!e.titlebar_dropdown_open());
            e.buffer_switcher_toggle(cx);
            e.titlebar_dropdown_input("buf-02", cx);
            e.titlebar_dropdown_select_current(cx);
            assert!(!e.titlebar_dropdown_open());
            assert_eq!(e.buffer_name(), "buf-02.rs");

            // New Buffer action closes switcher and creates a new buffer.
            e.buffer_switcher_toggle(cx);
            e.buffer_switcher_new_buffer(cx);
            assert!(!e.titlebar_dropdown_open());
            assert_eq!(e.buffer_name(), "[No Name]");
        });
    }

    #[gpui::test]
    fn buffer_switcher_shows_connected_remote_buffers_and_host_trigger(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            add_connected_host(
                e,
                1,
                "mac-mini",
                "https://kyles-mac-mini-rex.tail5582f.ts.net",
                vec![(10, "onebee", false), (20, "macros", true)],
            );

            // Make a remote buffer active.
            e.switch_to_doc(make_remote_proxy("mac-mini", 20, "macros"));

            e.buffer_switcher_toggle(cx);
            let view = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(view.trigger_remote);
            assert_eq!(view.trigger_label.as_ref(), "mac-mini");
            assert_eq!(
                view.trigger_subtitle.as_deref(),
                Some("kyles-mac-mini-rex.tail5582f.ts.net")
            );

            // Local group must NOT include the remote proxy buffer.
            assert_eq!(view.groups.len(), 2);
            assert_eq!(view.groups[0].status, BufferSwitcherHostStatus::Local);
            assert!(
                !view.groups[0]
                    .rows
                    .iter()
                    .any(|r| r.label.as_ref().contains("macros"))
            );

            // Remote group shows both remote buffers with `macros` active and modified.
            let remote_group = &view.groups[1];
            assert_eq!(remote_group.label.as_ref(), "mac-mini");
            assert_eq!(remote_group.status, BufferSwitcherHostStatus::Connected);
            assert_eq!(remote_group.rows.len(), 2);
            assert_eq!(remote_group.rows[0].label.as_ref(), "onebee");
            assert!(!remote_group.rows[0].active);
            assert_eq!(remote_group.rows[1].label.as_ref(), "macros");
            assert!(remote_group.rows[1].active);
            assert!(remote_group.rows[1].modified);
        });
    }

    #[gpui::test]
    fn buffer_switcher_keyboard_nav_and_add_host(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            for i in 0..13 {
                e.switch_to_doc(make_document(format!("file-{i:02}.rs"), None, ""));
            }
            // Switch back to file-00.rs (first visible row) so scroll starts at 0 on open.
            e.switch_to_buffer("file-00.rs", cx);

            // Open buffer switcher and navigate down past the viewport fold with arrows.
            e.buffer_switcher_toggle(cx);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT)
                    .scroll_offset,
                0.0
            );
            for _ in 0..13 {
                e.titlebar_dropdown_move(1, cx);
            }
            let down = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(down.selected, Some(12));
            assert!(down.scroll_offset > 0.0);

            // Navigate back up to the first row: scroll returns to 0 (header visible).
            for _ in 0..12 {
                e.titlebar_dropdown_move(-1, cx);
            }
            let top = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert_eq!(top.selected, Some(0));
            assert_eq!(top.scroll_offset, 0.0);

            // Add Remote Host folds the switcher cleanly.
            e.buffer_switcher_add_remote_host(cx);
            assert!(!e.titlebar_dropdown_open());
        });
    }

    #[gpui::test]
    fn titlebar_tabs_scope_strictly_to_active_local_or_remote_host(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Create two local buffers alongside *scratch*.
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            e.switch_to_doc(make_document("Cargo.toml".into(), None, ""));

            // Connect two remote hosts with distinct buffers.
            add_connected_host(
                e,
                1,
                "mac-mini",
                "https://mac-mini.ts.net",
                vec![(10, "onebee", false), (20, "macros", true)],
            );
            add_connected_host(
                e,
                2,
                "workstation",
                "https://workstation.ts.net",
                vec![(30, "server.rs", false)],
            );

            // Also open a remote proxy buffer in the background, then return to local.
            e.switch_to_doc(make_remote_proxy("mac-mini", 20, "macros"));
            e.switch_to_buffer("main.rs", cx);

            // 1. Local buffer active -> ONLY non-special local buffers appear by default.
            let local_tabs = e.titlebar_tabs();
            let labels: Vec<&str> = local_tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["main.rs", "Cargo.toml"]);
            assert!(local_tabs[0].active);
            assert!(!local_tabs[1].active);

            // Clicking a local pill tab switches buffers without reordering tabs.
            let cargo_target = local_tabs[1].target.clone();
            e.titlebar_tab_activate(&cargo_target, cx);
            assert_eq!(e.buffer_name(), "Cargo.toml");
            let after_click = e.titlebar_tabs();
            let labels: Vec<&str> = after_click.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["main.rs", "Cargo.toml"]);
            assert!(after_click[1].active);

            // 2. Remote host buffer active -> ONLY that remote host's buffers appear.
            e.switch_to_buffer("mac-mini:macros", cx);
            let mini_tabs = e.titlebar_tabs();
            let labels: Vec<&str> = mini_tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["onebee", "macros"]);
            assert!(!mini_tabs[0].active);
            assert!(mini_tabs[1].active);
            assert!(mini_tabs[1].modified);

            // 3. Switching to a second remote host shows ONLY that host's buffers.
            e.switch_to_doc(make_remote_proxy("workstation", 30, "server.rs"));
            let ws_tabs = e.titlebar_tabs();
            let labels: Vec<&str> = ws_tabs.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["server.rs"]);
            assert!(ws_tabs[0].active);
            assert_eq!(
                e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT)
                    .trigger_label
                    .as_ref(),
                "workstation"
            );

            // 4. Host header click switches cleanly back to local workspace.
            e.buffer_switcher_select_host(None, cx);
            assert!(e.active.remote.is_none());
            let back_local = e.titlebar_tabs();
            let labels: Vec<&str> = back_local.iter().map(|t| t.label.as_ref()).collect();
            assert_eq!(labels, vec!["main.rs", "Cargo.toml"]);

            // 5. Right-click on a pill tab opens the buffer context menu.
            e.titlebar_tab_open_context_menu(&back_local[0].target, point(px(200.), px(20.)), cx);
            assert!(e.context_menu_view().is_some());

            // 6. Close button / middle-click removes a clean local buffer tab;
            //    `*Messages*` created by the echo remains hidden while special
            //    buffers are off.
            e.titlebar_tab_close(&back_local[1].target, cx);
            let after_close: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(after_close, vec!["main.rs"]);

            // 7. Closing a modified connected remote tab prompts for confirmation;
            //    closing a clean connected remote tab kills it immediately.
            e.switch_to_buffer("mac-mini:macros", cx);
            let mini_tabs = e.titlebar_tabs();
            let clean_remote = mini_tabs
                .iter()
                .find(|t| t.label == "onebee")
                .unwrap()
                .target
                .clone();
            let modified_remote = mini_tabs
                .iter()
                .find(|t| t.label == "macros")
                .unwrap()
                .target
                .clone();

            e.titlebar_tab_close(&modified_remote, cx);
            assert!(matches!(
                e.minibuffer.as_ref().map(|m| &m.purpose),
                Some(MinibufferPurpose::Confirm(PendingAction::KillRemoteBuffer {
                    alias,
                    buf_id,
                    full_name,
                })) if alias == "mac-mini" && *buf_id == 20 && full_name == "mac-mini:macros"
            ));
            e.mb_abort(cx);
            assert!(e.has_buffer("mac-mini:macros"));

            e.titlebar_tab_close(&clean_remote, cx);
            assert!(e.minibuffer.is_none());
            assert_eq!(
                e.status.as_ref(),
                "multiplexer: killed mac-mini:onebee on host"
            );
        });
    }

    #[gpui::test]
    fn special_buffers_hidden_by_default_and_toggled_live(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Normal file buffer + terminal buffer (not special) + special buffers.
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            let mut term_doc = make_document("zsh · macros".into(), None, "");
            term_doc.special = Some("term".into());
            e.switch_to_doc(term_doc);
            let mut magit_doc = make_document("*magit*".into(), None, "");
            magit_doc.special = Some("magit".into());
            e.switch_to_doc(magit_doc);
            e.switch_to_buffer("main.rs", cx);

            // Remote host with one normal buffer, one terminal, and one special buffer.
            let handle = crate::multiplexer::client::MultiplexerClientHandle::closed_for_test();
            e.multiplexer_clients.connections.insert(
                "mac-mini".into(),
                crate::editor::multiplexer_client::MultiplexerHostConnection {
                    conn_id: 1,
                    alias: "mac-mini".into(),
                    url: "https://mac-mini.ts.net".into(),
                    handle,
                    client_id: 1,
                    last_session_id: None,
                    session: None,
                    remote_buffers: vec![
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 1,
                            name: "app.rs".into(),
                            kind: crate::multiplexer::BufferKind::Text,
                            major_mode: "rust".into(),
                            path: None,
                            modified: false,
                            read_only: false,
                            rev: 1,
                            special_mode: None,
                            size_hint: 0,
                        },
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 2,
                            name: "*terminal*".into(),
                            kind: crate::multiplexer::BufferKind::Terminal,
                            major_mode: "term-mode".into(),
                            path: None,
                            modified: false,
                            read_only: false,
                            rev: 1,
                            special_mode: Some("term".into()),
                            size_hint: 0,
                        },
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 3,
                            name: "*magit*".into(),
                            kind: crate::multiplexer::BufferKind::Special,
                            major_mode: "magit-status".into(),
                            path: None,
                            modified: false,
                            read_only: true,
                            rev: 1,
                            special_mode: Some("magit".into()),
                            size_hint: 0,
                        },
                    ],
                    connected: true,
                    last_error: None,
                },
            );

            // Default: special buffers hidden in both tab bar and dropdown; terminals shown.
            e.buffer_switcher_toggle(cx);
            let view_off = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(!view_off.show_special_buffers);
            let tabs_off: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(tabs_off, vec!["main.rs", "zsh · macros"]);
            let dd_local_off: Vec<&str> = view_off.groups[0]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(dd_local_off, vec!["main.rs", "zsh · macros"]);
            let dd_remote_off: Vec<&str> = view_off.groups[1]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(dd_remote_off, vec!["app.rs", "*terminal*"]);

            // Toggle ON: keeps dropdown open and reveals special buffers everywhere.
            e.buffer_switcher_toggle_special_buffers(cx);
            let view_on = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(view_on.open);
            assert!(view_on.show_special_buffers);
            let tabs_on: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(
                tabs_on,
                vec!["*scratch*", "main.rs", "zsh · macros", "*magit*"]
            );
            let dd_local_on: Vec<&str> = view_on.groups[0]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(
                dd_local_on,
                vec!["*scratch*", "main.rs", "zsh · macros", "*magit*"]
            );
            let dd_remote_on: Vec<&str> = view_on.groups[1]
                .rows
                .iter()
                .map(|r| r.label.as_ref())
                .collect();
            assert_eq!(dd_remote_on, vec!["app.rs", "*terminal*", "*magit*"]);

            // Remote tabs also respect the toggle.
            e.switch_to_doc(make_remote_proxy("mac-mini", 1, "app.rs"));
            let remote_tabs_on: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(remote_tabs_on, vec!["app.rs", "*terminal*", "*magit*"]);
            e.buffer_switcher_toggle_special_buffers(cx);
            let remote_tabs_off: Vec<String> = e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect();
            assert_eq!(remote_tabs_off, vec!["app.rs", "*terminal*"]);
        });
    }

    #[gpui::test]
    fn titlebar_tabs_and_pane_headers_resolve_agent_and_file_icons(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.switch_to_doc(make_document("main.rs".into(), None, ""));
            e.switch_to_doc(make_document("notes.org".into(), None, ""));
            for agent_name in [
                "Antigravity · add icons",
                "Claude · fix tests",
                "Cursor · refactor",
                "Codex · review",
                "zsh · cargo test",
            ] {
                let mut term_doc = make_document(agent_name.into(), None, "");
                term_doc.special = Some("term".into());
                e.switch_to_doc(term_doc);
            }
            e.switch_to_buffer("Claude · fix tests", cx);

            let tabs = e.titlebar_tabs();
            let pairs: Vec<(&str, TabIcon)> =
                tabs.iter().map(|t| (t.label.as_ref(), t.icon)).collect();
            assert_eq!(
                pairs,
                vec![
                    ("main.rs", TabIcon::Rust),
                    ("notes.org", TabIcon::Org),
                    ("Antigravity · add icons", TabIcon::Antigravity),
                    ("Claude · fix tests", TabIcon::Claude),
                    ("Cursor · refactor", TabIcon::Cursor),
                    ("Codex · review", TabIcon::Codex),
                    ("zsh · cargo test", TabIcon::Terminal),
                ]
            );
            // Active pane header resolves the same icon as the active tab.
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Claude);

            // Switching active buffer updates the pane header icon in lockstep.
            e.switch_to_buffer("Antigravity · add icons", cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Antigravity);
            e.switch_to_buffer("main.rs", cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Rust);
            e.switch_to_buffer("*scratch*", cx);
            assert_eq!(e.pane_tab_icon(e.selected_pane), TabIcon::Macros);
        });
    }

    #[gpui::test]
    fn multi_panel_workspace_collapses_into_one_tab_and_plus_creates_new_workspace(
        cx: &mut TestAppContext,
    ) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Workspace 1: open two panels side-by-side (zsh first, then Antigravity).
            let mut zsh = make_document("zsh · macros".into(), None, "");
            zsh.special = Some("term".into());
            e.switch_to_doc(zsh);

            e.split_window(SplitAxis::Horizontal, cx);
            let right_pane = e.layout.leaves()[1];
            e.select_pane(right_pane, cx);
            let mut agy = make_document("Antigravity · Add icons to tabs".into(), None, "");
            agy.special = Some("term".into());
            e.switch_to_doc(agy);

            // Both panels collapse into ONE workspace tab with stacked icons
            // ordered by panel creation (first opened on top: Terminal, then Antigravity).
            let tabs = e.titlebar_tabs();
            assert_eq!(tabs.len(), 1);
            assert!(tabs[0].active);
            assert_eq!(tabs[0].icons, vec![TabIcon::Terminal, TabIcon::Antigravity]);
            assert_eq!(tabs[0].buffers.len(), 2);
            assert_eq!(tabs[0].buffers[0].title.as_ref(), "zsh · macros");
            assert_eq!(
                tabs[0].buffers[1].title.as_ref(),
                "Antigravity · Add icons to tabs"
            );
            let ws1_target = tabs[0].target.clone();
            let ws1_id = match ws1_target {
                TitlebarTabTarget::Workspace { id } => id,
                other => panic!("expected Workspace tab target, got {other:?}"),
            };

            // Clicking "+" adds a second independent workspace tab with 1 fresh panel.
            e.new_workspace_tab(cx);
            assert_eq!(e.layout.leaves().len(), 1);
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));

            let two_tabs = e.titlebar_tabs();
            assert_eq!(two_tabs.len(), 2);
            assert!(!two_tabs[0].active);
            assert_eq!(
                two_tabs[0].icons,
                vec![TabIcon::Terminal, TabIcon::Antigravity]
            );
            assert!(two_tabs[1].active);
            assert_eq!(two_tabs[1].label.as_ref(), "main.rs");
            assert_eq!(two_tabs[1].icons, vec![TabIcon::Rust]);

            // Clicking the first buffer inside Workspace 1's hover popover restores
            // Workspace 1's 2-panel layout AND focuses pane 0 (`zsh · macros`).
            let first_pane_id = two_tabs[0].buffers[0].pane_id.unwrap();
            e.activate_workspace_pane(ws1_id, first_pane_id, cx);
            assert_eq!(e.layout.leaves().len(), 2);
            assert_eq!(e.selected_pane, first_pane_id);
            assert_eq!(e.active.name, "zsh · macros");

            // Closing Workspace 1 switches cleanly to Workspace 2 (`main.rs`).
            e.close_workspace_tab(ws1_id, cx);
            assert_eq!(e.layout.leaves().len(), 1);
            assert_eq!(e.active.name, "main.rs");
        });
    }
}
