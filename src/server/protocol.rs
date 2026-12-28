//! Edit-server line protocol (`Request`, `Reply`, parsing).

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change to [`Request`] / [`Reply`].
pub const PROTOCOL_VERSION: u32 = 1;
/// Largest request line accepted (thousands of paths fit).
pub(super) const MAX_REQUEST: u64 = 1 << 20;
/// How long a client has to send its request after connecting.
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a reply write may block before the client is given up on.
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// One file for the server to visit; `line` and `column` are 1-based.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileArg {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

/// What a client asks for. Paths are absolute (the client resolves them
/// against its own working directory).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    /// The TCP transport's shared secret; empty over a Unix socket.
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub wait: bool,
    #[serde(default)]
    pub files: Vec<FileArg>,
    /// Caller's working directory (used when creating a new tab group or
    /// opening a directory/terminal in the existing editor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// When true and `files` is empty, start a new workspace tab group in the
    /// existing editor (e.g. bare `macros` run from an external shell).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_tab_group: bool,
    /// True when the CLI was invoked from inside an embedded Macros terminal
    /// (`INSIDE_MACROS=1`). Keeps new buffers in the current/terminal tab group
    /// rather than starting a new tab group.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inside_macros: bool,
    /// Embedded Macros terminal ID (`MACROS_TERM_ID`), when present, so the
    /// server can target the exact tab group owning that terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term_id: Option<u64>,
}

/// A server → client message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "lowercase")]
pub enum Reply {
    /// The files are open in the editor.
    Opened {
        files: usize,
    },
    /// Every file a waiting client sent has been released.
    Done,
    Error {
        message: String,
    },
}

/// Parse one request line.
pub fn parse_request(line: &str) -> Result<Request, String> {
    let request: Request =
        serde_json::from_str(line.trim()).map_err(|e| format!("bad request: {e}"))?;
    if request.version != PROTOCOL_VERSION {
        return Err(format!(
            "protocol version {} not supported (this Macros speaks {PROTOCOL_VERSION})",
            request.version
        ));
    }
    Ok(request)
}

/// Encode a message as its wire line (JSON + `\n`).
pub(super) fn encode<T: Serialize>(message: &T) -> String {
    let mut line = serde_json::to_string(message).expect("plain data serializes");
    line.push('\n');
    line
}
