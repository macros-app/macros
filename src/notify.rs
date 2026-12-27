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
