//! Cross-platform OS notification banners (no Dock/taskbar bounce).
//!
//! Fired only when a buffer finishes background processing while the Macros
//! window itself is unfocused (and `notify-on-finish` is enabled). Each platform
//! dispatches asynchronously on a background thread so the UI thread never
//! blocks, and passes title/body via arguments or environment variables rather
//! than interpolating untrusted buffer names into scripts.

#[cfg(test)]
use std::sync::{Mutex, OnceLock};

#[cfg(test)]
static TEST_NOTIFICATIONS: OnceLock<Mutex<Vec<(String, String)>>> = OnceLock::new();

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
/// flashing the taskbar). Non-blocking; failures are ignored silently.
pub fn send_completion_banner(title: &str, body: &str) {
    let title = sanitize_banner_text(title);
    let body = sanitize_banner_text(body);
    if title.is_empty() && body.is_empty() {
        return;
    }

    #[cfg(test)]
    {
        let sink = TEST_NOTIFICATIONS.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut list) = sink.lock() {
            list.push((title, body));
        }
    }

    #[cfg(not(test))]
    {
        std::thread::spawn(move || {
            send_platform_banner(&title, &body);
        });
    }
}

#[cfg(all(not(test), target_os = "macos"))]
fn send_platform_banner(title: &str, body: &str) {
    use std::process::{Command, Stdio};

    // Pass title/body via `argv` rather than interpolating into AppleScript so
    // quotes, backslashes, or arbitrary buffer names can never break or inject.
    let _ = Command::new("osascript")
        .args([
            "-e",
            "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run",
            "--",
            title,
            body,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(all(not(test), any(target_os = "linux", target_os = "freebsd")))]
fn send_platform_banner(title: &str, body: &str) {
    use std::process::{Command, Stdio};

    let _ = Command::new("notify-send")
        .args(["--app-name=Macros", "--", title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(all(not(test), target_os = "windows"))]
fn send_platform_banner(title: &str, body: &str) {
    use std::process::{Command, Stdio};

    use crate::util::HideConsole;

    // Pass title/body via environment variables and XML-escape inside PowerShell
    // so arbitrary buffer names can never inject script or break Toast XML.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
$t = [System.Security.SecurityElement]::Escape($env:MACROS_NOTIFY_TITLE)
$b = [System.Security.SecurityElement]::Escape($env:MACROS_NOTIFY_BODY)
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$t</text><text>$b</text></binding></visual></toast>")
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Macros').Show($toast)
"#;

    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            SCRIPT,
        ])
        .env("MACROS_NOTIFY_TITLE", title)
        .env("MACROS_NOTIFY_BODY", body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .hide_console()
        .status();
}

#[cfg(all(
    not(test),
    not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "windows"
    ))
))]
fn send_platform_banner(_title: &str, _body: &str) {}

/// Drain recorded notifications during tests so each test starts cleanly and
/// can assert exact banner delivery without spawning OS notification processes.
#[cfg(test)]
pub fn take_test_notifications() -> Vec<(String, String)> {
    let sink = TEST_NOTIFICATIONS.get_or_init(|| Mutex::new(Vec::new()));
    sink.lock()
        .map(|mut l| std::mem::take(&mut *l))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_banner_text_collapses_control_chars_and_truncates() {
        assert_eq!(sanitize_banner_text("  hello\n\tworld  "), "hello world");
        let long = "a".repeat(250);
        let sanitized = sanitize_banner_text(&long);
        assert!(sanitized.ends_with('…'));
        assert_eq!(sanitized.chars().count(), 181);
    }
}
