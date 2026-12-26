//! Title-bar dropdown state, built-in buffer switcher, filtering, and
//! keyboard/click interaction for [`Editor`].

use std::collections::{BTreeMap, HashSet};

use gpui::{Context, SharedString};

use crate::multiplexer::config::{SavedHost, load_hosts};
use crate::multiplexer::multiplexer_state_dir;

use super::*;

/// Maximum visible rows in a Scheme title-bar dropdown before it begins to scroll.
pub(crate) const TITLEBAR_DROPDOWN_MAX_ROWS: usize = 10;
/// Fixed height (px) of one item row in a Scheme title-bar dropdown.
pub(crate) const TITLEBAR_DROPDOWN_ROW_HEIGHT: f32 = 24.0;
/// Fixed height (px) of the search bar at the top of a Scheme title-bar dropdown.
pub(crate) const TITLEBAR_DROPDOWN_SEARCH_HEIGHT: f32 = 30.0;
/// Fixed height (px) of the dim section heading above the rows.
pub(crate) const TITLEBAR_DROPDOWN_SECTION_HEIGHT: f32 = 22.0;
/// Vertical chrome overhead (px): top/bottom borders (2) + bottom padding (4) +
/// bottom viewport margin (12) so the menu never clips past the window edge.
const TITLEBAR_DROPDOWN_CHROME_PADDING: f32 = 18.0;

/// Maximum scrollable viewport height (px) for the built-in buffer switcher
/// popover before its buffer list begins to scroll (~10 buffers + headers).
pub(crate) const BUFFER_SWITCHER_MAX_HEIGHT: f32 = 312.0;
/// Fixed height (px) of the search bar at the top of the buffer switcher.
pub(crate) const BUFFER_SWITCHER_SEARCH_HEIGHT: f32 = 38.0;
/// Fixed height (px) of each host section header ("This Mac", remote hosts).
pub(crate) const BUFFER_SWITCHER_HEADER_HEIGHT: f32 = 28.0;
/// Fixed height (px) of each buffer / status row in the buffer switcher.
pub(crate) const BUFFER_SWITCHER_ROW_HEIGHT: f32 = 26.0;
/// Trailing spacing (px) after each host section in the buffer switcher.
pub(crate) const BUFFER_SWITCHER_GROUP_GAP: f32 = 4.0;
/// Fixed height (px) of the pinned footer button row ("Add Remote Host…").
pub(crate) const BUFFER_SWITCHER_FOOTER_ROW_HEIGHT: f32 = 28.0;
/// Total pinned footer chrome (1px hairline + 8px vertical padding + 1 row).
const BUFFER_SWITCHER_FOOTER_HEIGHT: f32 = 9.0 + BUFFER_SWITCHER_FOOTER_ROW_HEIGHT;
/// Vertical chrome overhead (px) for the buffer switcher panel (borders + bottom margin).
const BUFFER_SWITCHER_CHROME_PADDING: f32 = 20.0;

/// Platform-appropriate label for the local computer section in the buffer switcher.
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

/// Persistent editor state for the default title-bar buffer switcher pill.
#[derive(Default)]
pub(crate) struct BufferSwitcherState {
    pub(crate) open: bool,
    pub(crate) filter: String,
    pub(crate) cursor: usize,
    /// Keyboard-selected index into the filtered selectable rows.
    pub(crate) selected: Option<usize>,
    /// Vertical scroll offset in pixels over the scrollable group+row content.
    pub(crate) scroll_offset: f32,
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
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub status: BufferSwitcherHostStatus,
    pub rows: Vec<BufferSwitcherRow>,
}

/// Render snapshot of the default title-bar buffer switcher pill and popover.
#[derive(Debug, Clone)]
pub struct BufferSwitcherView {
    pub trigger_label: SharedString,
    pub trigger_subtitle: Option<SharedString>,
    pub trigger_remote: bool,
    pub open: bool,
    pub filter: String,
    pub cursor: usize,
    pub selected: Option<usize>,
    pub groups: Vec<BufferSwitcherGroup>,
    pub content_height: f32,
    pub max_viewport_height: f32,
    pub scroll_offset: f32,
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

/// Maximum rows a Scheme title-bar dropdown can show without scrolling in a
/// window of height `window_height` when anchored `top_offset` px from the top:
/// the lesser of [`TITLEBAR_DROPDOWN_MAX_ROWS`] (10) and however many rows fit
/// on screen (at least 1).
pub(crate) fn titlebar_dropdown_max_rows(window_height: f32, top_offset: f32) -> usize {
    let chrome = top_offset
        + TITLEBAR_DROPDOWN_SEARCH_HEIGHT
        + TITLEBAR_DROPDOWN_SECTION_HEIGHT
        + TITLEBAR_DROPDOWN_CHROME_PADDING;
    let available = (window_height - chrome).max(0.0);
    let screen_rows = (available / TITLEBAR_DROPDOWN_ROW_HEIGHT).floor().max(1.0) as usize;
    screen_rows.min(TITLEBAR_DROPDOWN_MAX_ROWS)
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

/// Maximum vertical scroll offset (px) for `item_count` rows in a viewport of
/// `max_visible` rows (`0.0` when all rows fit).
pub(crate) fn titlebar_dropdown_max_scroll(item_count: usize, max_visible: usize) -> f32 {
    let max_visible = max_visible.max(1);
    if item_count <= max_visible {
        0.0
    } else {
        (item_count - max_visible) as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT
    }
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
    // --- Built-in buffer switcher pill ---------------------------------------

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

    /// Build the filtered host groups and selectable actions for the buffer
    /// switcher from the editor's live local buffers, active remote multiplexer
    /// connections, and cached saved remote hosts.
    fn buffer_switcher_groups(&self) -> (Vec<BufferSwitcherGroup>, Vec<BufferSwitcherRowAction>) {
        let needle = self.buffer_switcher.filter.trim().to_lowercase();
        let filtering = !needle.is_empty();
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
        let mut local_docs: Vec<&Document> = self.docs().filter(|d| d.remote.is_none()).collect();
        local_docs.sort_by_key(|d| d.id);

        let mut local_rows = Vec::new();
        for doc in local_docs {
            if matches_filter(local_label, None, &doc.name) {
                let sel_idx = actions.len();
                actions.push(BufferSwitcherRowAction::SwitchLocal(doc.name.clone()));
                local_rows.push(BufferSwitcherRow {
                    label: doc.name.clone().into(),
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
                dimmed: true,
                modified: false,
                active: false,
                selectable_index: None,
                action: None,
            });
        }
        if !local_rows.is_empty() {
            groups.push(BufferSwitcherGroup {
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
                    if matches_filter(&alias, host_sub.as_deref(), &summary.name) {
                        let is_active = active_remote.is_some_and(|(a, bid, rname)| {
                            a == alias && (bid == summary.buf_id || rname == summary.name)
                        });
                        let action = BufferSwitcherRowAction::OpenRemote {
                            alias: alias.clone(),
                            remote_name: summary.name.clone(),
                        };
                        let sel_idx = actions.len();
                        actions.push(action.clone());
                        rows.push(BufferSwitcherRow {
                            label: summary.name.into(),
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
                    if matches_filter(&alias, host_sub.as_deref(), &remote.remote_name) {
                        let action = BufferSwitcherRowAction::SwitchLocalProxy(doc.name.clone());
                        let sel_idx = actions.len();
                        actions.push(action.clone());
                        rows.push(BufferSwitcherRow {
                            label: remote.remote_name.clone().into(),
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
                                    dimmed: true,
                                    modified: false,
                                    active: false,
                                    selectable_index: Some(sel_idx),
                                    action: Some(action),
                                });
                            } else {
                                rows.push(BufferSwitcherRow {
                                    label: SharedString::from("Offline"),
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
                    label: alias.into(),
                    subtitle: host_sub.map(SharedString::from),
                    status,
                    rows,
                });
            }
        }

        (groups, actions)
    }

    /// Render snapshot of the default title-bar buffer switcher pill + popover.
    pub fn buffer_switcher_view(&self, max_viewport_height: f32) -> BufferSwitcherView {
        let max_viewport_height = max_viewport_height.max(BUFFER_SWITCHER_ROW_HEIGHT);
        self.buffer_switcher_max_viewport_height
            .set(max_viewport_height);

        let (trigger_label, trigger_subtitle, trigger_remote) =
            if let Some(remote) = self.active.remote.as_deref() {
                let host_label = self
                    .multiplexer_clients
                    .connections
                    .get(&remote.host_alias)
                    .map(|c| host_display_from_url(&c.url))
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        self.buffer_switcher
                            .saved_hosts
                            .iter()
                            .find(|h| h.alias == remote.host_alias)
                            .map(|h| host_display_from_url(&h.url))
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| remote.host_alias.clone());
                (
                    SharedString::from(remote.remote_name.clone()),
                    Some(SharedString::from(host_label)),
                    true,
                )
            } else {
                (SharedString::from(self.active.name.clone()), None, false)
            };

        if !self.buffer_switcher.open {
            return BufferSwitcherView {
                trigger_label,
                trigger_subtitle,
                trigger_remote,
                open: false,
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

    /// Toggle the default title-bar buffer switcher popover, closing any open
    /// Scheme title-bar dropdown. When opening, refreshes saved hosts and
    /// scrolls the active buffer into view if it sits below the fold.
    pub fn buffer_switcher_toggle(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        let opening = !self.buffer_switcher.open;
        for d in &mut self.titlebar_dropdowns {
            Self::titlebar_dropdown_fold(d);
        }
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
            BufferSwitcherRowAction::SwitchLocal(name) => {
                let Some(doc) = self.doc_by_name(&name) else {
                    return;
                };
                let other_local_count = self
                    .docs()
                    .filter(|d| d.remote.is_none() && d.name != name)
                    .count();
                context_menu::BufferSwitcherContextTarget::Local {
                    name: doc.name.clone(),
                    path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    modified: doc.modified,
                    read_only: doc.read_only,
                    can_toggle_read_only: doc.special.is_none() && doc.grid.is_none(),
                    is_active: doc.id == self.active.id,
                    other_local_count,
                }
            }
            BufferSwitcherRowAction::OpenRemote { alias, remote_name } => {
                let Some(conn) = self.multiplexer_clients.connections.get(&alias) else {
                    return;
                };
                let Some(summary) = conn.remote_buffers.iter().find(|b| b.name == remote_name)
                else {
                    return;
                };
                let full_name =
                    crate::editor::multiplexer_client::remote_buffer_name(&alias, &summary.name);
                context_menu::BufferSwitcherContextTarget::Remote {
                    alias,
                    buf_id: summary.buf_id,
                    remote_name: summary.name.clone(),
                    path: summary.path.clone(),
                    modified: summary.modified,
                    is_open_locally: self.has_buffer(&full_name),
                }
            }
            BufferSwitcherRowAction::SwitchLocalProxy(full_name) => {
                let remote_name = self
                    .doc_by_name(&full_name)
                    .and_then(|d| d.remote.as_deref())
                    .map(|r| r.remote_name.clone())
                    .unwrap_or_else(|| full_name.clone());
                context_menu::BufferSwitcherContextTarget::LocalProxy {
                    full_name,
                    remote_name,
                }
            }
            BufferSwitcherRowAction::ConnectHost {
                alias,
                url,
                token,
                fingerprint,
            } => context_menu::BufferSwitcherContextTarget::OfflineHost {
                alias,
                url,
                token,
                fingerprint,
            },
        };
        self.open_buffer_switcher_context_menu(position, target, cx);
    }

    /// Create a fresh local buffer from the buffer switcher's header button.
    pub fn buffer_switcher_new_buffer(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        self.new_empty_buffer(cx);
    }

    /// Trigger the "Add Remote Host…" flow from the buffer switcher footer to
    /// add or pair a new remote multiplexer server.
    pub fn buffer_switcher_add_remote_host(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold();
        cx.notify();
        self.script.dispatch_action("multiplexer-attach", None);
    }

    fn buffer_switcher_input(&mut self, text: &str, cx: &mut Context<Self>) {
        let at = Self::titlebar_dropdown_byte_at(
            &self.buffer_switcher.filter,
            self.buffer_switcher.cursor,
        );
        self.buffer_switcher.filter.insert_str(at, text);
        self.buffer_switcher.cursor += text.chars().count();
        self.buffer_switcher.selected = None;
        self.buffer_switcher.scroll_offset = 0.0;
        cx.notify();
    }

    fn buffer_switcher_backspace(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.cursor > 0 {
            self.buffer_switcher.cursor -= 1;
            let at = Self::titlebar_dropdown_byte_at(
                &self.buffer_switcher.filter,
                self.buffer_switcher.cursor,
            );
            self.buffer_switcher.filter.remove(at);
            self.buffer_switcher.selected = None;
            self.buffer_switcher.scroll_offset = 0.0;
            cx.notify();
        }
    }

    fn buffer_switcher_delete(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.cursor < self.buffer_switcher.filter.chars().count() {
            let at = Self::titlebar_dropdown_byte_at(
                &self.buffer_switcher.filter,
                self.buffer_switcher.cursor,
            );
            self.buffer_switcher.filter.remove(at);
            self.buffer_switcher.selected = None;
            self.buffer_switcher.scroll_offset = 0.0;
            cx.notify();
        }
    }

    fn buffer_switcher_cursor_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let max = self.buffer_switcher.filter.chars().count();
        self.buffer_switcher.cursor = self
            .buffer_switcher
            .cursor
            .min(max)
            .saturating_add_signed(delta)
            .min(max);
        cx.notify();
    }

    fn buffer_switcher_cursor_set(&mut self, pos: usize, cx: &mut Context<Self>) {
        self.buffer_switcher.cursor = pos.min(self.buffer_switcher.filter.chars().count());
        cx.notify();
    }

    fn buffer_switcher_move(&mut self, delta: isize, cx: &mut Context<Self>) {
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

    fn buffer_switcher_select_current(&mut self, cx: &mut Context<Self>) {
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

    // --- Title-bar dropdowns (Scheme menus) ----------------------------------

    /// The rows surviving `filter` as `(original_index, label)` — the shared
    /// definition of "visible" for rendering, arrow keys, and Enter.
    pub(super) fn titlebar_dropdown_filtered(
        d: &TitlebarDropdownState,
    ) -> Vec<(usize, SharedString)> {
        let needle = d.filter.to_lowercase();
        d.items
            .iter()
            .enumerate()
            .filter(|(_, label)| needle.is_empty() || label.to_lowercase().contains(&needle))
            .map(|(index, label)| (index, label.clone()))
            .collect()
    }

    /// The unfolded Scheme title-bar menu, if any (at most one is open at a time).
    pub(super) fn titlebar_dropdown_open_mut(&mut self) -> Option<&mut TitlebarDropdownState> {
        self.titlebar_dropdowns.iter_mut().find(|d| d.open)
    }

    /// Fold `d` and clear its transient search state.
    pub(super) fn titlebar_dropdown_fold(d: &mut TitlebarDropdownState) {
        d.open = false;
        d.filter.clear();
        d.cursor = 0;
        d.selected = None;
        d.scroll_offset = 0.0;
    }

    /// Whether any title-bar dropdown menu (built-in buffer switcher or Scheme
    /// menu) is currently unfolded (and thus modal: editing keys belong to its
    /// search field, not the buffer).
    pub(super) fn titlebar_dropdown_open(&self) -> bool {
        self.buffer_switcher.open || self.titlebar_dropdowns.iter().any(|d| d.open)
    }

    /// Byte offset of char index `cursor` in `filter` (caret ops are
    /// char-indexed; `String` mutation wants bytes).
    pub(super) fn titlebar_dropdown_byte_at(filter: &str, cursor: usize) -> usize {
        filter
            .char_indices()
            .nth(cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(filter.len())
    }

    /// Render snapshots of the visible (non-empty) title-bar menus, left to
    /// right. `max_visible` caps visible rows (see [`titlebar_dropdown_max_rows`]).
    pub fn titlebar_dropdown_views(&self, max_visible: usize) -> Vec<TitlebarDropdownView> {
        let max_visible = max_visible.max(1);
        self.titlebar_dropdown_max_visible.set(max_visible);
        self.titlebar_dropdowns
            .iter()
            .filter(|d| !d.items.is_empty())
            .map(|d| {
                let items = Self::titlebar_dropdown_filtered(d);
                let max_scroll = titlebar_dropdown_max_scroll(items.len(), max_visible);
                TitlebarDropdownView {
                    key: d.key.clone(),
                    trigger: if d.active.is_empty() {
                        d.trigger.clone()
                    } else {
                        d.active.clone()
                    },
                    section: d.section.clone(),
                    placeholder: d.placeholder.clone(),
                    selected: d.selected.map(|s| s.min(items.len().saturating_sub(1))),
                    scroll_offset: d.scroll_offset.clamp(0.0, max_scroll),
                    max_visible,
                    items,
                    active: d.active.clone(),
                    open: d.open,
                    filter: d.filter.clone(),
                    cursor: d.cursor.min(d.filter.chars().count()),
                }
            })
            .collect()
    }

    /// Insert or replace the menu keyed `state.key`, keeping its position
    /// and — when it is unfolded (a find-file-hook re-publishing mid-browse) —
    /// its open state, filter, caret, selection, and scroll position. A menu
    /// emptied of items stays in the list (hidden, and folded) so it keeps its
    /// slot.
    pub(super) fn titlebar_dropdown_publish(&mut self, mut state: TitlebarDropdownState) {
        match self
            .titlebar_dropdowns
            .iter()
            .position(|d| d.key == state.key)
        {
            Some(i) => {
                let old = &self.titlebar_dropdowns[i];
                if !state.items.is_empty() {
                    state.open = old.open;
                    state.filter = old.filter.clone();
                    state.cursor = old.cursor;
                    state.selected = old.selected;
                    state.scroll_offset = old.scroll_offset;
                }
                self.titlebar_dropdowns[i] = state;
            }
            None => self.titlebar_dropdowns.push(state),
        }
    }

    /// A click on the trigger for dropdown `key`: unfold or fold its menu,
    /// folding any other (including the buffer switcher). The search field
    /// starts empty on every unfold, and no row is highlighted until an arrow
    /// key summons the keyboard selection.
    pub fn titlebar_dropdown_toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        self.buffer_switcher_fold();
        let max_visible = self.titlebar_dropdown_max_visible.get().max(1);
        for d in &mut self.titlebar_dropdowns {
            let open = d.key == key && !d.open;
            Self::titlebar_dropdown_fold(d);
            d.open = open;
            if open && !d.active.is_empty() {
                let max_scroll = titlebar_dropdown_max_scroll(d.items.len(), max_visible);
                if let Some(pos) = d.items.iter().position(|item| *item == d.active) {
                    let viewport_h = max_visible as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
                    let row_bottom = (pos + 1) as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
                    if row_bottom > viewport_h {
                        d.scroll_offset = (row_bottom - viewport_h).min(max_scroll);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Fold the open menu (buffer switcher or Scheme dropdown) without
    /// selecting (backdrop click, Escape, C-g).
    pub fn titlebar_dropdown_close(&mut self, cx: &mut Context<Self>) {
        let mut changed = self.context_menu.take().is_some();
        if self.buffer_switcher.open {
            self.buffer_switcher_fold();
            changed = true;
        }
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            Self::titlebar_dropdown_fold(d);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// A click on the row for item `index` (an index into the FULL item list,
    /// as carried by the filtered view) of dropdown `key`: fold the menu, then
    /// run the row's own command if it has one, else hand the row's label to
    /// the dropdown's callback (e.g. `(perspective-select "macros")`),
    /// mirroring `transient_click`'s close-then-dispatch shape.
    pub fn titlebar_dropdown_click(&mut self, key: &str, index: usize, cx: &mut Context<Self>) {
        let Some(d) = self.titlebar_dropdowns.iter_mut().find(|d| d.key == key) else {
            return;
        };
        let Some(item) = d.items.get(index).cloned() else {
            return;
        };
        Self::titlebar_dropdown_fold(d);
        let command = d.commands.get(index).filter(|c| !c.is_empty()).cloned();
        let callback = d.callback.clone();
        cx.notify();
        match command {
            Some(command) => self.script.dispatch_action(&command, None),
            None => self.script.dispatch_action(&callback, Some(item.as_ref())),
        }
    }

    /// Scroll the open dropdown `key` vertically by `delta_y` pixels (negative
    /// scrolls down, matching `ScrollWheelEvent::delta`).
    pub fn titlebar_dropdown_scroll(
        &mut self,
        key: &str,
        delta_y: f32,
        max_visible: usize,
        cx: &mut Context<Self>,
    ) {
        let max_visible = max_visible.max(1);
        self.titlebar_dropdown_max_visible.set(max_visible);
        let Some(d) = self
            .titlebar_dropdowns
            .iter_mut()
            .find(|d| d.key == key && d.open)
        else {
            return;
        };
        let len = Self::titlebar_dropdown_filtered(d).len();
        let max_scroll = titlebar_dropdown_max_scroll(len, max_visible);
        let next = (d.scroll_offset - delta_y).clamp(0.0, max_scroll);
        if (next - d.scroll_offset).abs() > f32::EPSILON {
            d.scroll_offset = next;
            cx.notify();
        }
    }

    /// Typed text while a menu is open (routed from the IME, like Helm's
    /// filter): insert at the caret. The keyboard selection and scroll reset —
    /// the narrowed list starts at the top with no highlight until arrows
    /// summon one (Enter still picks the top match).
    pub(super) fn titlebar_dropdown_input(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_input(text, cx);
            return;
        }
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.insert_str(at, text);
            d.cursor += text.chars().count();
            d.selected = None;
            d.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Backspace in the search field: delete the char before the caret.
    pub(super) fn titlebar_dropdown_backspace(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_backspace(cx);
            return;
        }
        if let Some(d) = self.titlebar_dropdown_open_mut()
            && d.cursor > 0
        {
            d.cursor -= 1;
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.remove(at);
            d.selected = None;
            d.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Forward delete in the search field: delete the char under the caret.
    pub(super) fn titlebar_dropdown_delete(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_delete(cx);
            return;
        }
        if let Some(d) = self.titlebar_dropdown_open_mut()
            && d.cursor < d.filter.chars().count()
        {
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.remove(at);
            d.selected = None;
            d.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Move the search-field caret by `delta` chars (Left/Right), clamped.
    pub(super) fn titlebar_dropdown_cursor_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_cursor_move(delta, cx);
            return;
        }
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let max = d.filter.chars().count();
            d.cursor = d.cursor.min(max).saturating_add_signed(delta).min(max);
            cx.notify();
        }
    }

    /// Place the search-field caret at char index `pos` (a click on the field,
    /// or Home/End via 0 / `usize::MAX`), clamped to the text.
    pub fn titlebar_dropdown_cursor_set(&mut self, pos: usize, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_cursor_set(pos, cx);
            return;
        }
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            d.cursor = pos.min(d.filter.chars().count());
            cx.notify();
        }
    }

    /// Move the keyboard selection by `delta` within the filtered rows,
    /// scrolling to keep the selected row in view. The first press summons the
    /// highlight at the top row.
    pub(super) fn titlebar_dropdown_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_move(delta, cx);
            return;
        }
        let max_visible = self.titlebar_dropdown_max_visible.get().max(1);
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let len = Self::titlebar_dropdown_filtered(d).len();
            if len == 0 {
                return;
            }
            let max = len - 1;
            let next = match d.selected {
                None => 0,
                Some(s) => s.min(max).saturating_add_signed(delta).min(max),
            };
            d.selected = Some(next);
            let max_scroll = titlebar_dropdown_max_scroll(len, max_visible);
            let viewport_h = max_visible as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
            let row_top = next as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
            let row_bottom = row_top + TITLEBAR_DROPDOWN_ROW_HEIGHT;
            let mut scroll = d.scroll_offset.clamp(0.0, max_scroll);
            if row_top < scroll {
                scroll = row_top;
            } else if row_bottom > scroll + viewport_h {
                scroll = (row_bottom - viewport_h).min(max_scroll);
            }
            d.scroll_offset = scroll;
            cx.notify();
        }
    }

    /// Enter: pick the keyboard-selected row, or — with no selection but a
    /// non-empty filter — the top match (type-and-enter, the picker idiom).
    pub(super) fn titlebar_dropdown_select_current(&mut self, cx: &mut Context<Self>) {
        if self.buffer_switcher.open {
            self.buffer_switcher_select_current(cx);
            return;
        }
        let Some(d) = self.titlebar_dropdowns.iter().find(|d| d.open) else {
            return;
        };
        let items = Self::titlebar_dropdown_filtered(d);
        let row = match d.selected {
            Some(s) => Some(s.min(items.len().saturating_sub(1))),
            None if !d.filter.is_empty() => Some(0),
            None => None,
        };
        if let Some(row) = row
            && let Some((index, _)) = items.get(row)
        {
            let (key, index) = (d.key.clone(), *index);
            self.titlebar_dropdown_click(&key, index, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    fn publish_menu(e: &mut Editor, title: &str, items: &[&str], active: &str) {
        e.titlebar_dropdown_publish(TitlebarDropdownState {
            key: title.to_string(),
            items: items.iter().map(|s| SharedString::from(*s)).collect(),
            commands: vec![String::new(); items.len()],
            active: SharedString::from(active),
            callback: "perspective-select".to_string(),
            trigger: SharedString::from(title),
            section: SharedString::from(title),
            placeholder: format!("Search {}…", title.to_lowercase()).into(),
            open: false,
            filter: String::new(),
            cursor: 0,
            selected: None,
            scroll_offset: 0.0,
        });
    }

    #[test]
    fn max_rows_caps_at_ten_and_adapts_to_short_windows() {
        let top = 38.0;
        // Tall screen: capped at 10 rows.
        assert_eq!(
            titlebar_dropdown_max_rows(900.0, top),
            TITLEBAR_DROPDOWN_MAX_ROWS
        );
        // Short screen (260px - 108px chrome = 152px => 6 rows of 24px).
        assert_eq!(titlebar_dropdown_max_rows(260.0, top), 6);
        // Tiny screen never drops below 1 row.
        assert_eq!(titlebar_dropdown_max_rows(100.0, top), 1);

        // Exactly max_visible rows fit without scrolling; one more starts scrolling.
        assert_eq!(titlebar_dropdown_max_scroll(10, 10), 0.0);
        assert_eq!(
            titlebar_dropdown_max_scroll(11, 10),
            TITLEBAR_DROPDOWN_ROW_HEIGHT
        );
        assert_eq!(
            titlebar_dropdown_max_scroll(7, 6),
            TITLEBAR_DROPDOWN_ROW_HEIGHT
        );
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
    fn dropdown_scrolls_with_wheel_arrows_filter_and_resize(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        let key = "Projects";
        let names: Vec<String> = (0..15).map(|i| format!("proj-{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        ed.update(cx, |e, cx| {
            publish_menu(e, key, &refs, "proj-00");
            e.titlebar_dropdown_toggle(key, cx);

            let views = e.titlebar_dropdown_views(TITLEBAR_DROPDOWN_MAX_ROWS);
            assert_eq!(views[0].max_visible, 10);
            assert_eq!(views[0].scroll_offset, 0.0);

            // Wheel scroll down (negative delta_y) and clamp at bottom/top.
            e.titlebar_dropdown_scroll(key, -48.0, 10, cx);
            assert_eq!(e.titlebar_dropdown_views(10)[0].scroll_offset, 48.0);
            e.titlebar_dropdown_scroll(key, -1000.0, 10, cx);
            assert_eq!(
                e.titlebar_dropdown_views(10)[0].scroll_offset,
                5.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );
            e.titlebar_dropdown_scroll(key, 1000.0, 10, cx);
            assert_eq!(e.titlebar_dropdown_views(10)[0].scroll_offset, 0.0);

            // Keyboard Down past row 9 scrolls to keep the selected row in view.
            for _ in 0..12 {
                e.titlebar_dropdown_move(1, cx);
            }
            let view = &e.titlebar_dropdown_views(10)[0];
            assert_eq!(view.selected, Some(11));
            assert_eq!(view.scroll_offset, 2.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT);

            // Keyboard Up back to row 0 scrolls back to top.
            for _ in 0..11 {
                e.titlebar_dropdown_move(-1, cx);
            }
            let view = &e.titlebar_dropdown_views(10)[0];
            assert_eq!(view.selected, Some(0));
            assert_eq!(view.scroll_offset, 0.0);

            // Filtering resets scroll_offset and disables scrolling when <= max_visible.
            e.titlebar_dropdown_scroll(key, -72.0, 10, cx);
            e.titlebar_dropdown_input("1", cx); // matches proj-01, proj-10..proj-14 (6 items)
            let view = &e.titlebar_dropdown_views(10)[0];
            assert_eq!(view.items.len(), 6);
            assert_eq!(view.scroll_offset, 0.0);

            // Clear filter, shrink screen cap to 5 rows, scroll to bottom, then expand back to 10.
            e.titlebar_dropdown_backspace(cx);
            e.titlebar_dropdown_scroll(key, -1000.0, 5, cx);
            assert_eq!(
                e.titlebar_dropdown_views(5)[0].scroll_offset,
                10.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );
            assert_eq!(
                e.titlebar_dropdown_views(10)[0].scroll_offset,
                5.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );

            // Re-opening a menu whose active item is past row 10 scrolls it into view.
            publish_menu(e, key, &refs, "proj-13");
            e.titlebar_dropdown_close(cx);
            e.titlebar_dropdown_toggle(key, cx);
            assert_eq!(
                e.titlebar_dropdown_views(10)[0].scroll_offset,
                4.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );
        });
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

            // Closed view still carries the active buffer name for the pill trigger.
            let closed = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(!closed.open);
            assert_eq!(closed.trigger_label.as_ref(), "buf-13.rs");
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
            // *scratch* + 14 created buffers = 15 local rows.
            assert_eq!(open.groups[0].rows.len(), 15);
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
    fn buffer_switcher_shows_connected_remote_buffers_and_pill_subtitle(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            // Simulate a connected remote multiplexer host with two buffers.
            let handle = crate::multiplexer::client::MultiplexerClientHandle::closed_for_test();
            e.multiplexer_clients.connections.insert(
                "mac-mini".into(),
                crate::editor::multiplexer_client::MultiplexerHostConnection {
                    conn_id: 1,
                    alias: "mac-mini".into(),
                    url: "https://kyles-mac-mini-rex.tail5582f.ts.net".into(),
                    handle,
                    client_id: 1,
                    last_session_id: None,
                    session: None,
                    remote_buffers: vec![
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 10,
                            name: "onebee".into(),
                            kind: crate::multiplexer::BufferKind::Text,
                            major_mode: "fundamental".into(),
                            path: None,
                            modified: false,
                            read_only: false,
                            rev: 1,
                            special_mode: None,
                            size_hint: 0,
                        },
                        crate::multiplexer::protocol::BufferSummary {
                            buf_id: 20,
                            name: "macros".into(),
                            kind: crate::multiplexer::BufferKind::Terminal,
                            major_mode: "term-mode".into(),
                            path: None,
                            modified: true,
                            read_only: false,
                            rev: 1,
                            special_mode: None,
                            size_hint: 0,
                        },
                    ],
                    connected: true,
                    last_error: None,
                },
            );

            // Make a remote buffer active.
            let mut remote_doc = make_document("mac-mini:macros".into(), None, "");
            remote_doc.remote = Some(Box::new(
                crate::editor::multiplexer_client::RemoteDocHandle {
                    host_alias: "mac-mini".into(),
                    remote_buf_id: 20,
                    remote_name: "macros".into(),
                    kind: crate::multiplexer::BufferKind::Terminal,
                    rev: 1,
                    inflight: None,
                    pending: Vec::new(),
                    remote_peers: Vec::new(),
                    disconnected: false,
                    suppress_send: false,
                },
            ));
            e.switch_to_doc(remote_doc);

            e.buffer_switcher_toggle(cx);
            let view = e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT);
            assert!(view.trigger_remote);
            assert_eq!(view.trigger_label.as_ref(), "macros");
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
    fn buffer_switcher_keyboard_nav_mutual_exclusion_and_add_host(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            for i in 0..12 {
                e.switch_to_doc(make_document(format!("file-{i:02}.rs"), None, ""));
            }
            // Switch back to *scratch* (first row) so scroll starts at 0 on open.
            e.switch_to_buffer("*scratch*", cx);

            // Opening a Scheme dropdown then opening buffer switcher folds the Scheme dropdown.
            publish_menu(e, "Tools", &["Alpha", "Beta"], "Alpha");
            e.titlebar_dropdown_toggle("Tools", cx);
            assert!(e.titlebar_dropdown_views(10)[0].open);
            e.buffer_switcher_toggle(cx);
            assert!(!e.titlebar_dropdown_views(10)[0].open);
            assert!(e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT).open);

            // Opening a Scheme dropdown folds the buffer switcher.
            e.titlebar_dropdown_toggle("Tools", cx);
            assert!(!e.buffer_switcher_view(BUFFER_SWITCHER_MAX_HEIGHT).open);
            assert!(e.titlebar_dropdown_views(10)[0].open);

            // Re-open buffer switcher and navigate down past the viewport fold with arrows.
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
}
