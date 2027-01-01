//! Connected-client registry, bounded backpressure outboxes, presence tracking,
//! and filtered broadcast hub for [`super::MultiplexerServer`].

use super::*;

/// Merge a newer incremental terminal delta into an older queued delta so
/// coalescing under backpressure never drops earlier dirty rows.
fn merge_term_deltas(older: &mut WireTermDelta, newer: WireTermDelta) {
    let mut rows: HashMap<usize, crate::multiplexer::protocol::WireTermRow> =
        older.dirty_rows.drain(..).map(|r| (r.row, r)).collect();
    for r in newer.dirty_rows {
        rows.insert(r.row, r);
    }
    let mut merged: Vec<_> = rows
        .into_values()
        .filter(|r| r.row < newer.rows as usize)
        .collect();
    merged.sort_by_key(|r| r.row);
    older.dirty_rows = merged;
    older.cols = newer.cols;
    older.rows = newer.rows;
    older.cursor_col = newer.cursor_col;
    older.cursor_row = newer.cursor_row;
    older.cursor_visible = newer.cursor_visible;
    older.cursor_shape = newer.cursor_shape;
    older.modes = newer.modes;
    if newer.cwd.is_some() {
        older.cwd = newer.cwd;
    }
    older.scrollback_count = newer.scrollback_count;
    if newer.prompt_marks.is_some() {
        older.prompt_marks = newer.prompt_marks;
    }
    if newer.images.is_some() {
        older.images = newer.images;
    }
}

/// Bounded per-client outbound queue with coalescing for transient frames.
pub(crate) struct ClientOutbox {
    queue: Mutex<OutboxInner>,
}

struct OutboxInner {
    frames: VecDeque<ServerMsg>,
    closed: bool,
    slow_consumer: bool,
}

impl ClientOutbox {
    pub(super) fn new() -> Self {
        Self {
            queue: Mutex::new(OutboxInner {
                frames: VecDeque::with_capacity(64),
                closed: false,
                slow_consumer: false,
            }),
        }
    }

    /// Enqueue `msg` without ever blocking the caller. Coalesces transient
    /// frames for the same `buf_id` when the queue is under pressure.
    pub(super) fn try_push(&self, msg: ServerMsg) -> bool {
        let mut inner = self.queue.lock().unwrap();
        if inner.closed {
            return false;
        }
        // Coalesce latest-wins frames (`PresenceUpdate`, `DecorationsDelta`,
        // `TabGroupsUpdated`, `ThemePalette`, `SyntaxHighlights`) and merge
        // incremental `TermOutput` rows when queued ahead.
        match msg {
            ServerMsg::TabGroupsUpdated { .. } => {
                if let Some(i) = inner
                    .frames
                    .iter()
                    .rposition(|m| matches!(m, ServerMsg::TabGroupsUpdated { .. }))
                {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::ThemePalette { .. } => {
                if let Some(i) = inner
                    .frames
                    .iter()
                    .rposition(|m| matches!(m, ServerMsg::ThemePalette { .. }))
                {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::SyntaxHighlights {
                buf_id,
                range_start,
                range_end,
                ..
            } => {
                // Replace a superseded highlight frame for the same buffer while
                // keeping the new frame at the tail so causal ordering after any
                // intervening `TextDelta` is preserved.
                if let Some(i) = inner.frames.iter().rposition(|m| {
                    matches!(
                        m,
                        ServerMsg::SyntaxHighlights {
                            buf_id: b,
                            range_start: s,
                            range_end: e,
                            ..
                        } if *b == buf_id && *s >= range_start && *e <= range_end
                    )
                }) && !inner
                    .frames
                    .iter()
                    .skip(i + 1)
                    .any(|m| matches!(m, ServerMsg::TextSnapshot { buf_id: b, .. } if *b == buf_id))
                {
                    inner.frames.remove(i);
                    inner.frames.push_back(msg);
                    return true;
                }
            }
            ServerMsg::PresenceUpdate { buf_id, .. } => {
                if let Some(i) = inner.frames.iter().position(
                    |m| matches!(m, ServerMsg::PresenceUpdate { buf_id: b, .. } if *b == buf_id),
                ) {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::DecorationsDelta { buf_id, .. } => {
                if let Some(i) = inner.frames.iter().rposition(
                    |m| matches!(m, ServerMsg::DecorationsDelta { buf_id: b, .. } if *b == buf_id),
                ) && !inner
                    .frames
                    .iter()
                    .skip(i + 1)
                    .any(|m| matches!(m, ServerMsg::TextSnapshot { buf_id: b, .. } if *b == buf_id))
                {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::TermOutput {
                buf_id,
                rev,
                delta,
                title,
                exited,
            } if inner.frames.len() >= CLIENT_QUEUE_CAP / 2 => {
                if let Some(i) = inner.frames.iter().rposition(
                    |m| matches!(m, ServerMsg::TermOutput { buf_id: b, .. } if *b == buf_id),
                ) && !inner
                    .frames
                    .iter()
                    .skip(i + 1)
                    .any(|m| matches!(m, ServerMsg::TermSnapshot { buf_id: b, .. } if *b == buf_id))
                    && let ServerMsg::TermOutput {
                        rev: ref mut older_rev,
                        delta: ref mut older,
                        title: ref mut older_title,
                        exited: ref mut older_exited,
                        ..
                    } = inner.frames[i]
                {
                    merge_term_deltas(older, delta);
                    *older_rev = rev;
                    if title.is_some() {
                        *older_title = title;
                    }
                    *older_exited |= exited;
                    return true;
                }
                if inner.frames.len() >= CLIENT_QUEUE_CAP {
                    inner.slow_consumer = true;
                    inner.closed = true;
                    return false;
                }
                inner.frames.push_back(ServerMsg::TermOutput {
                    buf_id,
                    rev,
                    delta,
                    title,
                    exited,
                });
                return true;
            }
            _ => {}
        }
        if inner.frames.len() >= CLIENT_QUEUE_CAP {
            inner.slow_consumer = true;
            inner.closed = true;
            return false;
        }
        inner.frames.push_back(msg);
        true
    }

    pub(crate) fn drain_batch(&self) -> (Vec<ServerMsg>, bool, bool) {
        let mut inner = self.queue.lock().unwrap();
        let out: Vec<_> = inner.frames.drain(..).collect();
        (out, inner.closed, inner.slow_consumer)
    }

    pub(super) fn close(&self) {
        let mut inner = self.queue.lock().unwrap();
        inner.closed = true;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.queue.lock().unwrap().closed
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ClientCaps {
    pub(crate) allow_deflate: bool,
    pub(crate) allow_tab_groups: bool,
    pub(crate) allow_syntax_highlights: bool,
    pub(crate) allow_theme: bool,
    pub(crate) allow_term_notifications: bool,
}

struct ClientSlot {
    client_id: ClientId,
    client_name: String,
    peer_label: String,
    permissions: PeerPermissions,
    paired_token_id: Option<String>,
    allow_tab_groups: bool,
    allow_syntax_highlights: bool,
    allow_theme: bool,
    allow_term_notifications: bool,
    suspended: bool,
    subscriptions: HashSet<BufferId>,
    outbox: Arc<ClientOutbox>,
    connected_since: Instant,
}

type PresenceMap = HashMap<BufferId, HashMap<ClientId, (String, CursorState)>>;

/// Shared pub/sub hub mapping connected clients and buffer subscriptions.
pub struct MultiplexerHub {
    next_client_id: AtomicU64,
    clients: Mutex<HashMap<ClientId, ClientSlot>>,
    presence: Mutex<PresenceMap>,
}

impl Default for MultiplexerHub {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiplexerHub {
    pub fn new() -> Self {
        Self {
            // 0 is reserved for HOST_CLIENT_ID.
            next_client_id: AtomicU64::new(1),
            clients: Mutex::new(HashMap::new()),
            presence: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn register_client(
        &self,
        client_name: String,
        peer_label: String,
        permissions: PeerPermissions,
        allow_deflate: bool,
    ) -> Result<(ClientId, Arc<ClientOutbox>), ()> {
        self.register_client_with_token(
            client_name,
            peer_label,
            permissions,
            None,
            ClientCaps {
                allow_deflate,
                ..Default::default()
            },
        )
    }

    pub(crate) fn register_client_with_token(
        &self,
        client_name: String,
        peer_label: String,
        permissions: PeerPermissions,
        paired_token_id: Option<String>,
        caps: ClientCaps,
    ) -> Result<(ClientId, Arc<ClientOutbox>), ()> {
        let mut guard = self.clients.lock().unwrap();
        if guard.len() >= MAX_CLIENTS {
            return Err(());
        }
        let client_id = self.next_client_id.fetch_add(1, Ordering::SeqCst);
        let outbox = Arc::new(ClientOutbox::new());
        guard.insert(
            client_id,
            ClientSlot {
                client_id,
                client_name,
                peer_label,
                permissions,
                paired_token_id,
                allow_tab_groups: caps.allow_tab_groups,
                allow_syntax_highlights: caps.allow_syntax_highlights,
                allow_theme: caps.allow_theme,
                allow_term_notifications: caps.allow_term_notifications,
                suspended: false,
                subscriptions: HashSet::new(),
                outbox: outbox.clone(),
                connected_since: Instant::now(),
            },
        );
        Ok((client_id, outbox))
    }

    pub(super) fn remove_client(&self, client_id: ClientId) {
        self.clients.lock().unwrap().remove(&client_id);
        let mut affected = Vec::new();
        {
            let mut pres = self.presence.lock().unwrap();
            for (&buf_id, map) in pres.iter_mut() {
                if map.remove(&client_id).is_some() {
                    affected.push(buf_id);
                }
            }
        }
        for buf_id in affected {
            self.broadcast_presence(buf_id);
        }
    }

    pub fn set_subscribed(&self, client_id: ClientId, buf_id: BufferId, subscribed: bool) {
        if let Some(slot) = self.clients.lock().unwrap().get_mut(&client_id) {
            if subscribed {
                slot.subscriptions.insert(buf_id);
            } else {
                slot.subscriptions.remove(&buf_id);
            }
        }
        if !subscribed {
            let removed = self
                .presence
                .lock()
                .unwrap()
                .get_mut(&buf_id)
                .is_some_and(|m| m.remove(&client_id).is_some());
            if removed {
                self.broadcast_presence(buf_id);
            }
        }
    }

    pub fn update_presence(&self, client_id: ClientId, buf_id: BufferId, cursor: CursorState) {
        let label = {
            let clients = self.clients.lock().unwrap();
            let Some(slot) = clients.get(&client_id) else {
                return;
            };
            if !slot.subscriptions.contains(&buf_id) {
                return;
            }
            slot.peer_label.clone()
        };
        self.presence
            .lock()
            .unwrap()
            .entry(buf_id)
            .or_default()
            .insert(client_id, (label, cursor));
        self.broadcast_presence(buf_id);
    }

    fn broadcast_presence(&self, buf_id: BufferId) {
        let peers = self
            .presence
            .lock()
            .unwrap()
            .get(&buf_id)
            .map(|m| {
                m.iter()
                    .map(
                        |(&cid, (label, cursor))| crate::multiplexer::protocol::RemotePeerCursor {
                            client_id: cid,
                            label: label.clone(),
                            color_slot: (cid % 8) as u8,
                            cursor: cursor.clone(),
                        },
                    )
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.broadcast_to_subscribers(buf_id, ServerMsg::PresenceUpdate { buf_id, peers });
    }

    /// Broadcast a message to all clients subscribed to `buf_id`.
    pub fn broadcast_to_subscribers(&self, buf_id: BufferId, msg: ServerMsg) {
        self.broadcast_to_subscribers_except(buf_id, None, msg);
    }

    /// Mark `client_id` as suspended (mobile background) or active again.
    /// Returns the client's sorted subscribed `BufferId`s so `Resume` can
    /// re-snapshot every open buffer in deterministic order.
    pub fn set_suspended(&self, client_id: ClientId, suspended: bool) -> Vec<BufferId> {
        let mut clients = self.clients.lock().unwrap();
        let Some(slot) = clients.get_mut(&client_id) else {
            return Vec::new();
        };
        slot.suspended = suspended;
        let mut subs: Vec<BufferId> = slot.subscriptions.iter().copied().collect();
        subs.sort_unstable();
        subs
    }

    /// Push `msg()` to every connected client matching `pred`. Avoids building
    /// `msg` when no client matches.
    fn broadcast_where(&self, pred: impl Fn(&ClientSlot) -> bool, msg: impl FnOnce() -> ServerMsg) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| pred(c))
            .map(|c| c.outbox.clone())
            .collect();
        if targets.is_empty() {
            return;
        }
        let msg = msg();
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Broadcast a message to all clients subscribed to `buf_id`, optionally
    /// excluding `exclude_client` (so the originating client receives its own
    /// `ack_client_op: Some(...)` delta without a duplicate unacked copy).
    pub fn broadcast_to_subscribers_except(
        &self,
        buf_id: BufferId,
        exclude_client: Option<ClientId>,
        msg: ServerMsg,
    ) {
        self.broadcast_where(
            |c| {
                !c.suspended
                    && c.subscriptions.contains(&buf_id)
                    && exclude_client != Some(c.client_id)
            },
            || msg,
        );
    }

    /// Whether `client_id` opted into `"syntax_highlights"` during `Hello`.
    pub fn client_allows_syntax_highlights(&self, client_id: ClientId) -> bool {
        self.clients
            .lock()
            .unwrap()
            .get(&client_id)
            .is_some_and(|c| c.allow_syntax_highlights)
    }

    /// Whether any active (non-suspended) client currently subscribed to `buf_id`
    /// opted into `"syntax_highlights"`.
    pub fn has_syntax_highlight_subscribers(&self, buf_id: BufferId) -> bool {
        self.clients
            .lock()
            .unwrap()
            .values()
            .any(|c| !c.suspended && c.allow_syntax_highlights && c.subscriptions.contains(&buf_id))
    }

    /// Broadcast a `ServerMsg::SyntaxHighlights` frame only to clients subscribed
    /// to `buf_id` that advertised `"syntax_highlights"` during `Hello`.
    pub fn broadcast_syntax_highlights(&self, buf_id: BufferId, msg: ServerMsg) {
        self.broadcast_syntax_highlights_except(buf_id, None, msg);
    }

    /// Broadcast a `ServerMsg::SyntaxHighlights` frame only to `"syntax_highlights"`
    /// subscribers of `buf_id`, optionally excluding `exclude_client`.
    pub fn broadcast_syntax_highlights_except(
        &self,
        buf_id: BufferId,
        exclude_client: Option<ClientId>,
        msg: ServerMsg,
    ) {
        self.broadcast_where(
            |c| {
                !c.suspended
                    && c.allow_syntax_highlights
                    && c.subscriptions.contains(&buf_id)
                    && exclude_client != Some(c.client_id)
            },
            || msg,
        );
    }

    /// Whether any active connected client opted into `"term_notifications"` during `Hello`.
    pub fn has_term_notification_subscribers(&self) -> bool {
        self.clients
            .lock()
            .unwrap()
            .values()
            .any(|c| !c.suspended && c.allow_term_notifications)
    }

    /// Broadcast a `ServerMsg::TermNotification` to all active connected clients
    /// that advertised `"term_notifications"` during `Hello` (regardless of
    /// whether they are currently subscribed to that terminal's live grid).
    pub fn broadcast_term_notification(&self, msg: ServerMsg) {
        self.broadcast_where(|c| !c.suspended && c.allow_term_notifications, || msg);
    }

    /// Whether any connected client opted into `"theme"` during `Hello`.
    pub fn has_theme_subscribers(&self) -> bool {
        self.clients.lock().unwrap().values().any(|c| c.allow_theme)
    }

    /// Broadcast the active host theme palette to all connected clients that
    /// advertised the `"theme"` capability during `Hello`.
    pub fn broadcast_theme(&self, theme: WireThemePalette) {
        self.broadcast_where(
            |c| !c.suspended && c.allow_theme,
            || ServerMsg::ThemePalette {
                theme: Box::new(theme),
            },
        );
    }

    /// Broadcast updated host workspace tab groups to all connected clients
    /// that advertised the `"tab_groups"` capability during `Hello`.
    pub fn broadcast_tab_groups(&self, tab_groups: Vec<WireTabGroup>) {
        self.broadcast_where(
            |c| !c.suspended && c.allow_tab_groups,
            || ServerMsg::TabGroupsUpdated { tab_groups },
        );
    }

    /// Broadcast a global session event (`BufferAdded`, `BufferRemoved`,
    /// `HostShuttingDown`) to every connected client.
    pub fn broadcast_all(&self, msg: ServerMsg) {
        if let ServerMsg::BufferRemoved { buf_id } = &msg {
            self.presence.lock().unwrap().remove(buf_id);
        }
        let targets: Vec<Arc<ClientOutbox>> = {
            let mut clients = self.clients.lock().unwrap();
            if let ServerMsg::BufferRemoved { buf_id } = &msg {
                for c in clients.values_mut() {
                    c.subscriptions.remove(buf_id);
                }
            }
            clients.values().map(|c| c.outbox.clone()).collect()
        };
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Send a targeted message to one specific connected client.
    pub fn send_to(&self, client_id: ClientId, msg: ServerMsg) -> bool {
        let target = self
            .clients
            .lock()
            .unwrap()
            .get(&client_id)
            .map(|c| c.outbox.clone());
        target.is_some_and(|o| o.try_push(msg))
    }

    /// Close every connected client's outbox cleanly without injecting a
    /// `Forbidden` error (used during graceful host shutdown).
    pub fn close_all_clean(&self) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .map(|c| c.outbox.clone())
            .collect();
        for outbox in targets {
            outbox.close();
        }
    }

    /// Force-disconnect a connected client (e.g. `[K] Kick` in `*multiplexer*`).
    pub fn kick(&self, client_id: ClientId) -> bool {
        if let Some(slot) = self.clients.lock().unwrap().get(&client_id) {
            let _ = slot.outbox.try_push(ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "disconnected by host".into(),
                client_op_id: None,
            });
            slot.outbox.close();
            return true;
        }
        false
    }

    /// Force-disconnect all live WebSocket sessions authenticated with `token_id`.
    pub fn kick_by_token_id(&self, token_id: &str) -> usize {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| c.paired_token_id.as_deref() == Some(token_id))
            .map(|c| c.outbox.clone())
            .collect();
        let count = targets.len();
        for outbox in targets {
            let _ = outbox.try_push(ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "paired device token revoked by host".into(),
                client_op_id: None,
            });
            outbox.close();
        }
        count
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    pub fn connected_clients(&self) -> Vec<ConnectedClientInfo> {
        self.clients
            .lock()
            .unwrap()
            .values()
            .map(|c| ConnectedClientInfo {
                client_id: c.client_id,
                client_name: c.client_name.clone(),
                peer_label: c.peer_label.clone(),
                permissions: c.permissions.clone(),
                subscribed_buffers: c.subscriptions.iter().copied().collect(),
                connected_since: c.connected_since,
            })
            .collect()
    }
}
