//! Cross-platform native OS notification banners (no Dock/taskbar bounce).
//!
//! Fired only when a buffer finishes background processing while the Macros
//! window itself is unfocused (and `notify-on-finish` is enabled). Delivery goes
//! through GPUI's native platform notification APIs:
//! - **macOS**: `UNUserNotificationCenter` (branded with `Macros.app`'s bundle
//!   identifier and icon; safely skipped when running as an unbundled dev binary
//!   rather than shelling out to `osascript` / Script Editor).
//! - **Linux**: XDG notifications over D-Bus (`notify-rust`) with app name
//!   `"Macros"`.
//! - **Windows**: WinRT `ToastNotificationManager` registered under our
//!   `AppUserModelID`.

use gpui::{App, SystemNotification, SystemNotificationResponse};

/// Bundle identifier / AppUserModelID shared with `scripts/build_macos.sh`.
pub const APP_IDENTIFIER: &str = "dev.macros.macros";

/// User-visible application name for OS notification centers.
pub const APP_NAME: &str = "Macros";

const COMPLETION_TAG_PREFIX: &str = "completion:";
const OSC99_TAG_PREFIX: &str = "osc99:";

/// Build the notification tag for a buffer completion banner. Reusing the same
/// tag replaces any earlier banner for the same buffer and lets click responses
/// jump straight back to it.
pub fn completion_tag(buffer_name: &str) -> String {
    format!("{COMPLETION_TAG_PREFIX}{buffer_name}")
}

/// Extract the buffer name from a completion notification tag.
pub fn parse_completion_tag(tag: &str) -> Option<&str> {
    tag.strip_prefix(COMPLETION_TAG_PREFIX)
}

/// Build the notification tag for a Kitty `OSC 99` terminal notification.
pub fn osc99_tag(term_id: u64, notif_id: &str) -> String {
    format!("{OSC99_TAG_PREFIX}{term_id}:{notif_id}")
}

/// Extract `(term_id, notif_id)` from an `OSC 99` notification tag.
pub fn parse_osc99_tag(tag: &str) -> Option<(u64, &str)> {
    let rest = tag.strip_prefix(OSC99_TAG_PREFIX)?;
    let (tid_str, nid) = rest.split_once(':')?;
    let tid = tid_str.parse::<u64>().ok()?;
    Some((tid, nid))
}

/// Register Macros's OS app identity and notification click handler.
///
/// Must be called once during app startup (before opening windows so Windows
/// picks up the `AppUserModelID` cleanly).
pub fn init(cx: &App, mut on_response: impl 'static + FnMut(SystemNotificationResponse, &mut App)) {
    cx.set_app_identity(APP_IDENTIFIER, APP_NAME);
    cx.on_system_notification_response(move |response, cx| {
        on_response(response, cx);
    });
}

/// Collapse newlines and control characters so notification banners stay clean
/// and single-line across every OS notification center.
fn sanitize_banner_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(200));
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.chars().count() >= 180 {
            out.push('…');
            break;
        }
    }
    out.trim().to_string()
}

/// Display a native OS notification banner (without bouncing the Dock or
/// flashing the taskbar). Non-blocking; no-op when notification delivery is
/// unavailable (e.g. denied permission or an unbundled macOS dev binary).
pub fn send_completion_banner(cx: &App, buffer_name: &str, title: &str, body: &str) {
    let title = sanitize_banner_text(title);
    let body = sanitize_banner_text(body);
    if title.is_empty() && body.is_empty() {
        return;
    }

    cx.show_system_notification(SystemNotification {
        tag: completion_tag(buffer_name).into(),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

/// Retract a previously delivered completion banner for `buffer_name`, if the
/// OS notification center supports dismissal.
pub fn dismiss_completion_banner(cx: &App, buffer_name: &str) {
    cx.dismiss_system_notification(&completion_tag(buffer_name));
}

/// Display a Kitty `OSC 99` desktop notification banner for terminal `term_id`.
pub fn send_terminal_notification(
    cx: &App,
    term_id: u64,
    notif: &rustty::DesktopNotification,
    fallback_title: &str,
) {
    let title = sanitize_banner_text(if notif.title.is_empty() {
        notif.app_name.as_deref().unwrap_or(fallback_title)
    } else {
        &notif.title
    });
    let body = sanitize_banner_text(&notif.body);
    if title.is_empty() && body.is_empty() {
        return;
    }

    cx.show_system_notification(SystemNotification {
        tag: osc99_tag(term_id, &notif.id).into(),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

/// Retract a previously delivered `OSC 99` desktop notification for `term_id`.
pub fn dismiss_terminal_notification(cx: &App, term_id: u64, notif_id: &str) {
    cx.dismiss_system_notification(&osc99_tag(term_id, notif_id));
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    #[test]
    fn sanitize_banner_text_collapses_control_chars_and_truncates() {
        assert_eq!(sanitize_banner_text("  hello\n\tworld  "), "hello world");
        let long = "a".repeat(250);
        let sanitized = sanitize_banner_text(&long);
        assert!(sanitized.ends_with('…'));
        assert_eq!(sanitized.chars().count(), 181);
    }

    #[test]
    fn completion_tag_round_trips_buffer_name() {
        let tag = completion_tag("*terminal: agy*");
        assert_eq!(parse_completion_tag(&tag), Some("*terminal: agy*"));
        assert_eq!(parse_completion_tag("other:foo"), None);
    }

    #[test]
    fn osc99_tag_round_trips_term_and_notif_id() {
        let tag = osc99_tag(42, "build-1");
        assert_eq!(parse_osc99_tag(&tag), Some((42, "build-1")));
        assert_eq!(parse_osc99_tag("completion:*term*"), None);
    }

    #[gpui::test]
    fn send_and_dismiss_osc99_terminal_notification(cx: &mut TestAppContext) {
        let notif = rustty::DesktopNotification {
            id: "job-7".to_string(),
            title: "Build Done".to_string(),
            body: "All tests passed\n0 warnings".to_string(),
            ..Default::default()
        };
        cx.update(|cx| {
            cx.set_app_identity(APP_IDENTIFIER, APP_NAME);
            send_terminal_notification(cx, 9, &notif, APP_NAME);
        });
        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].tag.as_ref(), "osc99:9:job-7");
        assert_eq!(shown[0].title.as_ref(), "Build Done");
        assert_eq!(shown[0].body.as_ref(), "All tests passed 0 warnings");

        cx.update(|cx| {
            dismiss_terminal_notification(cx, 9, "job-7");
        });
        assert!(cx.delivered_system_notifications().is_empty());
    }

    #[gpui::test]
    fn send_and_dismiss_completion_banner_uses_gpui_system_notifications(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_app_identity(APP_IDENTIFIER, APP_NAME);
            send_completion_banner(cx, "*compilation*", APP_NAME, "build\nfinished");
        });

        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].tag.as_ref(), "completion:*compilation*");
        assert_eq!(shown[0].title.as_ref(), APP_NAME);
        assert_eq!(shown[0].body.as_ref(), "build finished");
        assert_eq!(cx.delivered_system_notifications().len(), 1);

        cx.update(|cx| {
            dismiss_completion_banner(cx, "*compilation*");
        });
        assert!(cx.delivered_system_notifications().is_empty());
        assert_eq!(
            cx.dismissed_system_notifications(),
            vec![gpui::SharedString::from("completion:*compilation*")]
        );
    }
}
