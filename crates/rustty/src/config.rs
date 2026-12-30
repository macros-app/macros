//! Themes, clipboard policies, terminal configuration, and shell command builders.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::grid::CursorShape;
use crate::shell_integration::ShellIntegration;
use crate::style::{ColorPalette, TerminalRgb};

/// Color theme for a Rustty terminal, including the 256-color palette, cursor, and optional
/// selection colors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTheme {
    pub name: String,
    pub palette: ColorPalette,
    pub selection_background: Option<TerminalRgb>,
    pub selection_foreground: Option<TerminalRgb>,
    /// When `true`, bold text using ANSI colors 0..=7 renders with bright variants 8..=15.
    pub bold_is_bright: bool,
    /// Optional minimum WCAG 2.1 contrast ratio scaled by 10 (`0` = disabled, `45` = `4.5:1` AA,
    /// `70` = `7.0:1` AAA). When set, foreground text colors below the threshold are nudged toward
    /// white or black against their cell background for guaranteed legibility.
    pub minimum_contrast_x10: u16,
}

impl Default for TerminalTheme {
    fn default() -> Self {
        Self::ghostty()
    }
}

impl TerminalTheme {
    /// Default modern dark theme inspired by Ghostty / One Dark.
    pub fn ghostty() -> Self {
        Self {
            name: "Ghostty".to_string(),
            palette: ColorPalette::new(
                TerminalRgb::from_hex(0xECEFF4),
                TerminalRgb::from_hex(0x1E2128),
                TerminalRgb::from_hex(0x88C0D0),
                None,
            ),
            selection_background: Some(TerminalRgb::from_hex(0x3E4452)),
            selection_foreground: None,
            bold_is_bright: false,
            minimum_contrast_x10: 0,
        }
    }

    pub fn tokyo_night() -> Self {
        const ANSI: [u32; 16] = [
            0x15161E, 0xF7768E, 0x9ECE6A, 0xE0AF68, 0x7AA2F7, 0xBB9AF7, 0x7DCFFF, 0xA9B1D6,
            0x414868, 0xF7768E, 0x9ECE6A, 0xE0AF68, 0x7AA2F7, 0xBB9AF7, 0x7DCFFF, 0xC0CAF5,
        ];
        Self {
            name: "Tokyo Night".to_string(),
            palette: ColorPalette::new(
                TerminalRgb::from_hex(0xC0CAF5),
                TerminalRgb::from_hex(0x1A1B26),
                TerminalRgb::from_hex(0xC0CAF5),
                Some(ANSI.map(TerminalRgb::from_hex)),
            ),
            selection_background: Some(TerminalRgb::from_hex(0x33467C)),
            selection_foreground: None,
            bold_is_bright: false,
            minimum_contrast_x10: 0,
        }
    }

    pub fn catppuccin_mocha() -> Self {
        const ANSI: [u32; 16] = [
            0x45475A, 0xF38BA8, 0xA6E3A1, 0xF9E2AF, 0x89B4FA, 0xF5C2E7, 0x94E2D5, 0xBAC2DE,
            0x585B70, 0xF38BA8, 0xA6E3A1, 0xF9E2AF, 0x89B4FA, 0xF5C2E7, 0x94E2D5, 0xA6ADC8,
        ];
        Self {
            name: "Catppuccin Mocha".to_string(),
            palette: ColorPalette::new(
                TerminalRgb::from_hex(0xCDD6F4),
                TerminalRgb::from_hex(0x1E1E2E),
                TerminalRgb::from_hex(0xF5E0DC),
                Some(ANSI.map(TerminalRgb::from_hex)),
            ),
            selection_background: Some(TerminalRgb::from_hex(0x585B70)),
            selection_foreground: Some(TerminalRgb::from_hex(0xCDD6F4)),
            bold_is_bright: false,
            minimum_contrast_x10: 0,
        }
    }

    pub fn nord() -> Self {
        const ANSI: [u32; 16] = [
            0x3B4252, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x88C0D0, 0xE5E9F0,
            0x4C566A, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x8FBCBB, 0xECEFF4,
        ];
        Self {
            name: "Nord".to_string(),
            palette: ColorPalette::new(
                TerminalRgb::from_hex(0xD8DEE9),
                TerminalRgb::from_hex(0x2E3440),
                TerminalRgb::from_hex(0xD8DEE9),
                Some(ANSI.map(TerminalRgb::from_hex)),
            ),
            selection_background: Some(TerminalRgb::from_hex(0x434C5E)),
            selection_foreground: None,
            bold_is_bright: false,
            minimum_contrast_x10: 0,
        }
    }

    pub fn solarized_dark() -> Self {
        const ANSI: [u32; 16] = [
            0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
            0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
        ];
        Self {
            name: "Solarized Dark".to_string(),
            palette: ColorPalette::new(
                TerminalRgb::from_hex(0x839496),
                TerminalRgb::from_hex(0x002B36),
                TerminalRgb::from_hex(0x93A1A1),
                Some(ANSI.map(TerminalRgb::from_hex)),
            ),
            selection_background: Some(TerminalRgb::from_hex(0x073642)),
            selection_foreground: Some(TerminalRgb::from_hex(0x93A1A1)),
            bold_is_bright: false,
            minimum_contrast_x10: 0,
        }
    }

    pub fn solarized_light() -> Self {
        const ANSI: [u32; 16] = [
            0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
            0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
        ];
        Self {
            name: "Solarized Light".to_string(),
            palette: ColorPalette::new(
                TerminalRgb::from_hex(0x657B83),
                TerminalRgb::from_hex(0xFDF6E3),
                TerminalRgb::from_hex(0x586E75),
                Some(ANSI.map(TerminalRgb::from_hex)),
            ),
            selection_background: Some(TerminalRgb::from_hex(0xEEE8D5)),
            selection_foreground: Some(TerminalRgb::from_hex(0x586E75)),
            bold_is_bright: false,
            minimum_contrast_x10: 0,
        }
    }

    pub fn built_in_themes() -> Vec<Self> {
        vec![
            Self::ghostty(),
            Self::tokyo_night(),
            Self::catppuccin_mocha(),
            Self::nord(),
            Self::solarized_dark(),
            Self::solarized_light(),
        ]
    }
}

/// Policy controlling how OSC 52 clipboard requests from terminal applications are handled.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardPolicy {
    /// Emit both clipboard write and read-query events to the host app.
    Allow,
    /// Allow apps to write to the clipboard via OSC 52, but suppress clipboard read queries (`?`).
    #[default]
    WriteOnly,
    /// Ignore all OSC 52 clipboard requests.
    Deny,
}

/// Complete configuration for creating a [`Terminal`](crate::Terminal) or [`TerminalSession`](crate::TerminalSession).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalConfiguration {
    pub cols: usize,
    pub rows: usize,
    pub max_scrollback: usize,
    pub theme: TerminalTheme,
    pub cursor_shape: CursorShape,
    pub term: String,
    pub term_program: String,
    pub term_program_version: String,
    pub clipboard_policy: ClipboardPolicy,
    /// Allow Kitty Graphics local file (`t=f`), temp-file (`t=t`), and shared-memory (`t=s`) transfers.
    /// Disable for untrusted or remote sessions.
    pub allow_file_graphics_transfer: bool,
    /// When `true`, Unicode `East_Asian_Width=Ambiguous` characters occupy 2 columns instead of 1.
    pub ambiguous_width_is_wide: bool,
    /// Maximum duration Mode 2026 Synchronized Output may hold the display frozen before
    /// automatically unfreezing (`Duration::ZERO` disables the timeout). Defaults to 1 second.
    pub sync_output_timeout: Duration,
}

impl Default for TerminalConfiguration {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            max_scrollback: 10_000,
            theme: TerminalTheme::ghostty(),
            cursor_shape: CursorShape::Block,
            term: "xterm-256color".to_string(),
            term_program: "Rustty".to_string(),
            term_program_version: env!("CARGO_PKG_VERSION").to_string(),
            clipboard_policy: ClipboardPolicy::WriteOnly,
            // Terminal output is untrusted; Kitty `t=f`/`t=t`/`t=s` transfers let it
            // read host files and delete temp/shm objects. Opt in only for trusted
            // local sessions.
            allow_file_graphics_transfer: false,
            ambiguous_width_is_wide: false,
            sync_output_timeout: Duration::from_secs(1),
        }
    }
}

/// Specification for a shell or command to run inside a PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommand {
    pub executable: String,
    pub arguments: Vec<String>,
    pub environment: HashMap<String, String>,
    pub working_directory: Option<PathBuf>,
}

impl ShellCommand {
    pub fn new(executable: impl Into<String>) -> Self {
        Self {
            executable: executable.into(),
            arguments: Vec::new(),
            environment: HashMap::new(),
            working_directory: None,
        }
    }

    pub fn command(
        executable: impl Into<String>,
        arguments: Vec<String>,
        working_directory: Option<PathBuf>,
        environment: HashMap<String, String>,
    ) -> Self {
        Self {
            executable: executable.into(),
            arguments,
            environment,
            working_directory,
        }
    }

    /// Launches the user's configured default shell (`$SHELL` on Unix, PowerShell/cmd on Windows),
    /// optionally as a login shell (`-l`) with optional automatic OSC 7 / OSC 133 shell integration.
    pub fn default_shell(
        login: bool,
        working_directory: Option<PathBuf>,
        environment: HashMap<String, String>,
        shell_integration: bool,
    ) -> Self {
        #[cfg(unix)]
        let (shell, args) = {
            let s = std::env::var("SHELL")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| {
                    if std::path::Path::new("/bin/zsh").exists() {
                        "/bin/zsh".to_string()
                    } else {
                        "/bin/sh".to_string()
                    }
                });
            let a = if login {
                vec!["-l".to_string()]
            } else {
                Vec::new()
            };
            (s, a)
        };
        #[cfg(windows)]
        let (shell, args) = {
            let _ = login;
            let s = std::env::var("COMSPEC")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "powershell.exe".to_string());
            (s, Vec::new())
        };

        let cmd = Self {
            executable: shell,
            arguments: args,
            environment,
            working_directory,
        };
        if shell_integration {
            ShellIntegration::apply(cmd, None)
        } else {
            cmd
        }
    }

    /// Returns a copy of this command with automatic OSC 7 / OSC 133 shell integration hooks applied.
    pub fn with_shell_integration(self) -> Self {
        ShellIntegration::apply(self, None)
    }

    /// Runs an inline shell command via `/bin/sh -c <script>` (or a custom shell).
    pub fn shell_script(
        script: impl Into<String>,
        shell: Option<String>,
        working_directory: Option<PathBuf>,
        environment: HashMap<String, String>,
    ) -> Self {
        #[cfg(unix)]
        let sh = shell.unwrap_or_else(|| "/bin/sh".to_string());
        #[cfg(windows)]
        let sh = shell.unwrap_or_else(|| "cmd.exe".to_string());

        #[cfg(unix)]
        let args = vec!["-c".to_string(), script.into()];
        #[cfg(windows)]
        let args = vec!["/C".to_string(), script.into()];

        Self {
            executable: sh,
            arguments: args,
            environment,
            working_directory,
        }
    }
}
