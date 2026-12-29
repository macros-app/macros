//! Cross-platform non-blocking pseudoterminal (PTY) driver (POSIX PTY on Unix, ConPTY on Windows).

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::PtyProcess;
#[cfg(windows)]
pub use windows::PtyProcess;

/// Dimensions passed when creating or resizing a PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl PtySize {
    pub fn new(cols: usize, rows: usize, pixel_width: usize, pixel_height: usize) -> Self {
        Self {
            cols: cols.clamp(1, u16::MAX as usize) as u16,
            rows: rows.clamp(1, u16::MAX as usize) as u16,
            pixel_width: pixel_width.min(u16::MAX as usize) as u16,
            pixel_height: pixel_height.min(u16::MAX as usize) as u16,
        }
    }
}

/// Spawn parameters for [`PtyProcess::start`].
#[derive(Debug, Clone)]
pub struct PtySpawnConfig {
    pub executable: String,
    pub arguments: Vec<String>,
    pub environment: HashMap<String, String>,
    pub working_directory: Option<PathBuf>,
    pub size: PtySize,
    pub term: String,
    pub term_program: String,
    pub term_program_version: String,
}

impl PtySpawnConfig {
    /// Builds the child environment by inheriting the current process env,
    /// injecting `TERM`/`COLORTERM`/`TERM_PROGRAM`/`TERM_PROGRAM_VERSION`
    /// (and `LANG=en_US.UTF-8` if unset on Unix), and applying explicit overrides.
    pub(crate) fn merged_environment(&self) -> HashMap<String, String> {
        let mut merged: HashMap<String, String> = std::env::vars().collect();
        merged.insert("TERM".to_string(), self.term.clone());
        merged.insert("COLORTERM".to_string(), "truecolor".to_string());
        merged.insert("TERM_PROGRAM".to_string(), self.term_program.clone());
        merged.insert(
            "TERM_PROGRAM_VERSION".to_string(),
            self.term_program_version.clone(),
        );
        #[cfg(unix)]
        merged
            .entry("LANG".to_string())
            .or_insert_with(|| "en_US.UTF-8".to_string());
        for (k, v) in &self.environment {
            merged.insert(k.clone(), v.clone());
        }
        merged
    }
}

/// Callback invoked with a borrowed slice of coalesced raw bytes read from the PTY.
pub type PtyOutputCallback = Box<dyn Fn(&[u8]) + Send + Sync>;
/// Callback invoked when the PTY child process exits with its exit code.
pub type PtyExitCallback = Box<dyn Fn(i32) + Send + Sync>;

/// Callbacks invoked by the PTY background I/O reactor.
pub struct PtyCallbacks {
    /// Borrowed slice of coalesced raw bytes read from the PTY (zero-copy; valid for the call).
    pub on_output: PtyOutputCallback,
    pub on_exit: PtyExitCallback,
}

/// Errors surfaced when spawning or driving a PTY child process.
#[derive(Debug)]
pub enum PtyError {
    Io(std::io::Error),
    Message(String),
}

impl fmt::Display for PtyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "PTY I/O error: {e}"),
            Self::Message(m) => write!(f, "PTY error: {m}"),
        }
    }
}

impl std::error::Error for PtyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Message(_) => None,
        }
    }
}

impl From<std::io::Error> for PtyError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<PtyError> for std::io::Error {
    fn from(err: PtyError) -> Self {
        match err {
            PtyError::Io(e) => e,
            PtyError::Message(m) => std::io::Error::other(m),
        }
    }
}
