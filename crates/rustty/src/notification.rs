//! Kitty Desktop Notifications Protocol (`OSC 99 ; <meta> ; <payload> ST`)
//! parser, chunked transfer reassembly, and live notification state tracking.

use std::collections::HashMap;

use crate::base64;

/// Maximum buffered payload bytes per pending notification (guards against OOM).
const MAX_NOTIFICATION_BYTES: usize = 64 * 1024;
/// Maximum number of concurrently tracked pending or live notification IDs.
const MAX_TRACKED_NOTIFICATIONS: usize = 64;
/// Maximum number of action buttons per notification.
const MAX_BUTTONS: usize = 8;

/// Urgency level for an `OSC 99` desktop notification (`u=0|1|2`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NotificationUrgency {
    Low = 0,
    #[default]
    Normal = 1,
    Critical = 2,
}

/// Condition controlling when the host should display an `OSC 99` notification (`o=`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotificationOccasion {
    /// Always show the notification regardless of window/tab focus.
    #[default]
    Always,
    /// Show only when the terminal window does not have OS keyboard focus.
    Unfocused,
    /// Show only when the terminal pane/tab is not visible or window is unfocused.
    Invisible,
}

/// Completed desktop notification emitted via Kitty `OSC 99`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotification {
    /// Sanitized client-provided identifier (`i=`), or empty string if anonymous.
    pub id: String,
    pub title: String,
    pub body: String,
    pub urgency: NotificationUrgency,
    pub occasion: NotificationOccasion,
    /// Whether activating/clicking the notification should focus the terminal (`a=focus`).
    pub focus_on_activate: bool,
    /// Whether activating/clicking the notification should emit an `OSC 99` report (`a=report`).
    pub report_on_activate: bool,
    /// Whether closing/dismissing the notification should emit an `OSC 99` close report (`c=1`).
    pub report_on_close: bool,
    /// Optional action button labels (`p=buttons`).
    pub buttons: Vec<String>,
    /// Optional application name (`f=`).
    pub app_name: Option<String>,
    /// Optional display timeout in milliseconds (`w=`).
    pub timeout_ms: Option<i32>,
    /// Optional notification sound hint (`s=`).
    pub sound: Option<String>,
}

impl Default for DesktopNotification {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            body: String::new(),
            urgency: NotificationUrgency::Normal,
            occasion: NotificationOccasion::Always,
            focus_on_activate: true,
            report_on_activate: false,
            report_on_close: false,
            buttons: Vec::new(),
            app_name: None,
            timeout_ms: None,
            sound: None,
        }
    }
}

/// Action produced when [`NotificationStore::process`] handles an `OSC 99` sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationAction {
    /// Display (or update) a completed desktop notification.
    Show(DesktopNotification),
    /// Dismiss a previously displayed notification by `id`.
    Close { id: String },
    /// Write an `OSC 99` protocol response back to the PTY (e.g. `p=?` or `p=alive`).
    Reply(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PayloadKind {
    Title,
    Body,
    Buttons,
    Close,
    Alive,
    Query,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingNotification {
    notif: DesktopNotification,
    total_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveMeta {
    report_on_activate: bool,
    report_on_close: bool,
}

/// Manages chunked `OSC 99` notification reassembly and live notification reporting metadata.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NotificationStore {
    pending: HashMap<String, PendingNotification>,
    live_order: Vec<String>,
    live_meta: HashMap<String, LiveMeta>,
}

impl NotificationStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.live_order.clear();
        self.live_meta.clear();
    }

    /// Returns currently tracked live notification IDs in insertion order.
    pub fn live_ids(&self) -> &[String] {
        &self.live_order
    }

    /// Processes the body after `99;` in an `OSC 99` sequence.
    pub fn process(&mut self, body: &str) -> Option<NotificationAction> {
        let (meta_part, payload_raw) = match body.split_once(';') {
            Some((m, p)) => (m, p),
            None => ("", body),
        };

        let mut id = String::new();
        let mut done = true;
        let mut base64_encoded = false;
        let mut payload_kind = PayloadKind::Title;
        let mut urgency: Option<NotificationUrgency> = None;
        let mut occasion: Option<NotificationOccasion> = None;
        let mut focus_override: Option<bool> = None;
        let mut report_override: Option<bool> = None;
        let mut report_on_close: Option<bool> = None;
        let mut app_name: Option<String> = None;
        let mut timeout_ms: Option<i32> = None;
        let mut sound: Option<String> = None;

        if !meta_part.is_empty() {
            for pair in meta_part.split(':') {
                let Some((k, v)) = pair.split_once('=') else {
                    continue;
                };
                match k {
                    "i" => id = sanitize_id(v),
                    "d" => done = v != "0",
                    "e" => base64_encoded = v == "1",
                    "p" => {
                        payload_kind = match v {
                            "title" | "" => PayloadKind::Title,
                            "body" => PayloadKind::Body,
                            "buttons" => PayloadKind::Buttons,
                            "close" => PayloadKind::Close,
                            "alive" => PayloadKind::Alive,
                            "?" => PayloadKind::Query,
                            _ => PayloadKind::Unknown,
                        };
                    }
                    "u" => {
                        urgency = match v {
                            "0" => Some(NotificationUrgency::Low),
                            "1" => Some(NotificationUrgency::Normal),
                            "2" => Some(NotificationUrgency::Critical),
                            _ => None,
                        };
                    }
                    "o" => {
                        occasion = match v {
                            "always" => Some(NotificationOccasion::Always),
                            "unfocused" => Some(NotificationOccasion::Unfocused),
                            "invisible" => Some(NotificationOccasion::Invisible),
                            _ => None,
                        };
                    }
                    "a" => {
                        for tok in v.split(',') {
                            match tok.trim() {
                                "focus" => focus_override = Some(true),
                                "-focus" => focus_override = Some(false),
                                "report" => report_override = Some(true),
                                "-report" => report_override = Some(false),
                                _ => {}
                            }
                        }
                    }
                    "c" => report_on_close = Some(v == "1"),
                    "f" if !v.is_empty() => {
                        app_name = Some(v.chars().take(128).collect());
                    }
                    "w" => {
                        if let Ok(ms) = v.parse::<i32>() {
                            timeout_ms = Some(ms);
                        }
                    }
                    "s" if !v.is_empty() => {
                        sound = Some(v.chars().take(64).collect());
                    }
                    _ => {}
                }
            }
        }

        match payload_kind {
            PayloadKind::Query => {
                let prefix = if id.is_empty() {
                    String::new()
                } else {
                    format!("i={id}:")
                };
                return Some(NotificationAction::Reply(format!(
                    "\x1b]99;{prefix}p=?;a=focus,report:o=always,unfocused,invisible:u=0,1,2:p=title,body,buttons,close,alive,?:c=1:w=1\x1b\\"
                )));
            }
            PayloadKind::Alive => {
                let prefix = if id.is_empty() {
                    String::new()
                } else {
                    format!("i={id}:")
                };
                let ids = self.live_order.join(",");
                return Some(NotificationAction::Reply(format!(
                    "\x1b]99;{prefix}p=alive;{ids}\x1b\\"
                )));
            }
            PayloadKind::Close => {
                if id.is_empty() {
                    return None;
                }
                self.pending.remove(&id);
                self.remove_live(&id);
                return Some(NotificationAction::Close { id });
            }
            PayloadKind::Title
            | PayloadKind::Body
            | PayloadKind::Buttons
            | PayloadKind::Unknown => {}
        }

        let decoded_payload = if payload_raw.is_empty() {
            String::new()
        } else if base64_encoded {
            base64::decode(payload_raw.as_bytes())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        } else {
            payload_raw.to_string()
        };

        if !self.pending.contains_key(&id) && self.pending.len() >= MAX_TRACKED_NOTIFICATIONS {
            // Evict an arbitrary stale incomplete entry so pending map stays bounded.
            if let Some(evict_key) = self.pending.keys().next().cloned() {
                self.pending.remove(&evict_key);
            }
        }

        let entry = self
            .pending
            .entry(id.clone())
            .or_insert_with(|| PendingNotification {
                notif: DesktopNotification {
                    id: id.clone(),
                    ..DesktopNotification::default()
                },
                total_bytes: 0,
            });

        if let Some(u) = urgency {
            entry.notif.urgency = u;
        }
        if let Some(o) = occasion {
            entry.notif.occasion = o;
        }
        if let Some(f) = focus_override {
            entry.notif.focus_on_activate = f;
        }
        if let Some(r) = report_override {
            entry.notif.report_on_activate = r;
        }
        if let Some(c) = report_on_close {
            entry.notif.report_on_close = c;
        }
        if let Some(app) = app_name {
            entry.notif.app_name = Some(app);
        }
        if let Some(w) = timeout_ms {
            entry.notif.timeout_ms = Some(w);
        }
        if let Some(s) = sound {
            entry.notif.sound = Some(s);
        }

        let remaining = MAX_NOTIFICATION_BYTES.saturating_sub(entry.total_bytes);
        if remaining > 0 && !decoded_payload.is_empty() {
            let chunk = truncate_utf8(&decoded_payload, remaining);
            match payload_kind {
                PayloadKind::Title => {
                    entry.notif.title.push_str(chunk);
                    entry.total_bytes += chunk.len();
                }
                PayloadKind::Body => {
                    entry.notif.body.push_str(chunk);
                    entry.total_bytes += chunk.len();
                }
                PayloadKind::Buttons => {
                    for label in chunk.split(['\u{2028}', '\n']) {
                        let trimmed = label.trim();
                        if !trimmed.is_empty() && entry.notif.buttons.len() < MAX_BUTTONS {
                            entry.notif.buttons.push(trimmed.to_string());
                            entry.total_bytes += trimmed.len();
                        }
                    }
                }
                _ => {}
            }
        }

        if !done {
            return None;
        }

        let completed = self.pending.remove(&id)?.notif;
        if completed.title.is_empty() && completed.body.is_empty() {
            return None;
        }

        if !completed.id.is_empty() {
            self.record_live(
                &completed.id,
                LiveMeta {
                    report_on_activate: completed.report_on_activate,
                    report_on_close: completed.report_on_close,
                },
            );
        }

        Some(NotificationAction::Show(completed))
    }

    /// Generates an `OSC 99` activation response if the notification requested `a=report`,
    /// and removes the notification from the live set.
    pub fn on_activated(&mut self, id: &str, button_index: Option<usize>) -> Option<String> {
        let meta = self.remove_live(id)?;
        if !meta.report_on_activate || id.is_empty() {
            return None;
        }
        Some(Self::encode_activation(id, button_index))
    }

    /// Generates an `OSC 99` close response if the notification requested `c=1`,
    /// and removes the notification from the live set.
    pub fn on_closed(&mut self, id: &str) -> Option<String> {
        let meta = self.remove_live(id)?;
        if !meta.report_on_close || id.is_empty() {
            return None;
        }
        Some(Self::encode_close(id))
    }

    /// Encodes a Kitty `OSC 99` activation response (`button_index` is 0-based; wire format is 1-based).
    pub fn encode_activation(id: &str, button_index: Option<usize>) -> String {
        match button_index {
            Some(idx) => format!("\x1b]99;i={id};{}\x1b\\", idx + 1),
            None => format!("\x1b]99;i={id};\x1b\\"),
        }
    }

    /// Encodes a Kitty `OSC 99` close response.
    pub fn encode_close(id: &str) -> String {
        format!("\x1b]99;i={id}:p=close;\x1b\\")
    }

    fn record_live(&mut self, id: &str, meta: LiveMeta) {
        if !self.live_meta.contains_key(id) {
            if self.live_order.len() >= MAX_TRACKED_NOTIFICATIONS {
                let oldest = self.live_order.remove(0);
                self.live_meta.remove(&oldest);
            }
            self.live_order.push(id.to_string());
        }
        self.live_meta.insert(id.to_string(), meta);
    }

    fn remove_live(&mut self, id: &str) -> Option<LiveMeta> {
        self.live_order.retain(|x| x != id);
        self.live_meta.remove(id)
    }
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
        .take(128)
        .collect()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
