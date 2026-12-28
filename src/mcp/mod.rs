//! An MCP (Model Context Protocol) server, for debugging the editor and
//! developing Scheme packages with an AI assistant: it can evaluate Steel in
//! the live editor and read buffers, messages, and documentation.
//!
//! OFF by default. `(set-option "mcp-server" #t)` starts it (see
//! `Editor::reconcile_mcp_server`); `M-x mcp-server-info` shows how to connect.
//!
//! Transport: MCP "streamable HTTP" with plain JSON responses (no SSE), on
//! 127.0.0.1 only. Because `eval` runs arbitrary code, every request must carry
//! `Authorization: Bearer <token>`, and requests whose `Host`/`Origin` aren't
//! local are refused — the spec's guard against DNS-rebinding attacks from a
//! web page in the user's browser.
//!
//! This module is the protocol and HTTP layer only. Editor access goes through
//! [`Backend`] (implemented in `editor/mcp.rs`), which keeps it testable.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[cfg(test)]
use serde_json::{Value, json};

/// Protocol revisions we speak, newest first. Supports the modern stateless
/// `2026-07-28` revision (`server/discover`, per-request `MCP-Protocol-Version`
/// and `_meta` version checks) alongside backwards-compatible `initialize`
/// handshakes for `2025-11-25`, `2025-06-18`, `2025-03-26`, and `2024-11-05`.
const PROTOCOL_VERSIONS: &[&str] = &[
    "2026-07-28",
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

/// `_meta` key carrying the per-request protocol version in MCP `2026-07-28`.
pub(super) const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

/// JSON-RPC error code for `UnsupportedProtocolVersionError` (MCP `2026-07-28`).
pub(super) const UNSUPPORTED_PROTOCOL_VERSION_CODE: i64 = -32022;

pub(super) fn is_supported_version(version: &str) -> bool {
    PROTOCOL_VERSIONS.contains(&version)
}

pub(super) fn unsupported_version_error(
    id: serde_json::Value,
    requested: &str,
) -> serde_json::Value {
    crate::jsonrpc::error_response_with_data(
        id,
        UNSUPPORTED_PROTOCOL_VERSION_CODE,
        "Unsupported protocol version",
        serde_json::json!({
            "supported": PROTOCOL_VERSIONS,
            "requested": requested,
        }),
    )
}

/// Largest request body accepted (an `eval` of a whole package file fits).
const MAX_BODY: usize = 8 << 20;
/// Request line + headers. Read before authentication, so it is kept small.
const MAX_HEAD: u64 = 64 << 10;
/// Connections served at once; more are closed immediately. Clients send one
/// request per connection, so this only bites a flood.
const MAX_CONNECTIONS: usize = 16;
/// Wall-clock budget for a whole request to arrive (a slow-drip client can't
/// hold a connection slot by sending a byte every few seconds).
const REQUEST_DEADLINE: Duration = Duration::from_secs(15);
/// How long a refused request's remaining bytes are read off before closing
/// (see [`close_unread`]).
const LINGER: Duration = Duration::from_millis(500);

/// Structured workspace pane / tab-group mutation executed by the MCP
/// `manage_layout` tool.
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutOp {
    SplitRight {
        pane_id: Option<usize>,
        ratio: Option<f32>,
        buffer: Option<String>,
        terminal: bool,
    },
    SplitBelow {
        pane_id: Option<usize>,
        ratio: Option<f32>,
        buffer: Option<String>,
        terminal: bool,
    },
    ClosePane {
        pane_id: Option<usize>,
    },
    CloseOtherPanes,
    FocusPane {
        pane_id: Option<usize>,
        direction: Option<String>,
    },
    ToggleZoom {
        pane_id: Option<usize>,
    },
    MovePane {
        pane_id: Option<usize>,
        target_pane_id: usize,
        side: String,
    },
    Balance,
    NewTabGroup,
    SwitchTabGroup {
        tab_group_id: Option<u64>,
        direction: Option<String>,
        pane_id: Option<usize>,
        buffer: Option<String>,
    },
    CloseTabGroup {
        tab_group_id: Option<u64>,
    },
}

impl LayoutOp {
    /// Whether this operation may dispatch an async Scheme action (such as
    /// spawning a terminal or configured startup buffer) that should settle
    /// before reading back the final workspace layout.
    pub fn may_dispatch_async(&self) -> bool {
        matches!(
            self,
            Self::SplitRight { terminal: true, .. }
                | Self::SplitBelow { terminal: true, .. }
                | Self::NewTabGroup
        )
    }

    /// Short action name for the `*mcp-server*` log.
    pub fn action_name(&self) -> &'static str {
        match self {
            Self::SplitRight { .. } => "split_right",
            Self::SplitBelow { .. } => "split_below",
            Self::ClosePane { .. } => "close_pane",
            Self::CloseOtherPanes => "close_other_panes",
            Self::FocusPane { .. } => "focus_pane",
            Self::ToggleZoom { .. } => "toggle_zoom",
            Self::MovePane { .. } => "move_pane",
            Self::Balance => "balance",
            Self::NewTabGroup => "new_tab_group",
            Self::SwitchTabGroup { .. } => "switch_tab_group",
            Self::CloseTabGroup { .. } => "close_tab_group",
        }
    }
}

/// What the server needs from the editor. Every method may block; each runs
/// on the connection's own thread, never on the UI thread.
pub trait Backend: Send + Sync + 'static {
    /// Evaluate Steel source in the live editor, applying any editor commands
    /// it queues.
    fn eval(&self, code: &str) -> EvalReport;
    /// A buffer's text and state (the current buffer when `name` is None),
    /// optionally just lines `start..end` (0-based, end-exclusive) and with
    /// overlay face spans.
    fn buffer_text(
        &self,
        name: Option<&str>,
        lines: Option<(usize, usize)>,
        faces: bool,
    ) -> Result<String, String>;
    /// Every buffer, one per line, the current one marked; optionally grouped
    /// by workspace tab group.
    fn list_buffers(&self, grouped: bool) -> Result<String, String>;
    /// Live synchronous snapshot of all workspace tab groups, split trees,
    /// panes (including active/zoomed/modified/unread/running state), and
    /// unattached buffers.
    fn workspace_layout(&self) -> Result<String, String>;
    /// Apply a structured pane or tab-group mutation and return the updated
    /// workspace layout.
    fn manage_layout(&self, op: LayoutOp) -> Result<String, String>;
    /// The last `count` echo-area messages.
    fn messages(&self, count: usize) -> Result<String, String>;
    /// Press `keys` (see the `press_keys` tool) in the editor's window, as if
    /// typed, and report the editor's state afterwards.
    fn press_keys(&self, keys: &str) -> Result<String, String>;
    /// Record one line in the editor's `*mcp-server*` buffer.
    fn log(&self, line: String);
}

/// The outcome of an `eval`.
#[derive(Debug, Default, PartialEq)]
pub struct EvalReport {
    /// The printed result, when evaluation produced one.
    pub value: Option<String>,
    pub error: Option<String>,
    /// Echo-area messages the evaluation produced.
    pub messages: Vec<String>,
    /// How many editor commands it queued (and the editor applied).
    pub commands: usize,
}

/// One taken connection slot; dropping it frees the slot.
struct SlotGuard(Arc<AtomicUsize>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A running server. Dropping it (or [`McpServer::stop`]) shuts it down.
pub struct McpServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl McpServer {
    /// Bind 127.0.0.1:`port` and serve on a background thread. `restarting`
    /// means a server of ours just let go of this port, so a brief `AddrInUse`
    /// is our own listener still closing: wait it out. Otherwise the port
    /// belongs to someone else, so fail at once rather than stall the caller
    /// (the editor calls this on its UI thread).
    pub fn start(
        port: u16,
        token: String,
        backend: Arc<dyn Backend>,
        restarting: bool,
    ) -> std::io::Result<McpServer> {
        let retries = if restarting { 20 } else { 0 };
        let mut attempt = 0;
        let listener = loop {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempt < retries => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(25));
                }
                result => break result?,
            }
        };
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let token = Arc::new(token);
        let active = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("mcp-server".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let stream = match stream {
                        Ok(stream) => stream,
                        Err(_) => {
                            // Out of file descriptors and the like: back off
                            // instead of spinning on a failing accept.
                            std::thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                    };
                    if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        active.fetch_sub(1, Ordering::SeqCst);
                        continue; // dropping `stream` closes it
                    }
                    let (backend, token, active) = (backend.clone(), token.clone(), active.clone());

                    // One thread per connection: a long `eval` mustn't block
                    // a concurrent `messages` call.
                    // The slot is released when the guard drops — including when
                    // a tool call panics and unwinds the connection thread, which
                    // would otherwise leak it until all slots were gone.
                    let slot = SlotGuard(active);
                    let _ = std::thread::Builder::new()
                        .name("mcp-conn".into())
                        .spawn(move || {
                            let _slot = slot;
                            serve_connection(stream, &token, backend.as_ref());
                        });
                }
            })?;
        Ok(McpServer { port, stop })
    }

    /// Stop accepting connections. In-flight requests finish on their own.
    pub fn stop(&self) {
        if !self.stop.swap(true, Ordering::SeqCst) {
            // Wake the blocking accept so the thread sees the flag and exits.
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
                Duration::from_millis(200),
            );
        }
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

mod http;
mod tools;

#[cfg(test)]
use crate::util::constant_time_eq as token_matches;
#[cfg(test)]
use http::is_local_host;
use http::serve_connection;
#[cfg(test)]
use tools::handle_message;
pub use tools::tool_names;
#[cfg(test)]
use tools::unquote;

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;

    /// A fake editor: eval echoes the code back as a value; logs are kept.
    #[derive(Default)]
    struct Fake {
        logs: Mutex<Vec<String>>,
    }

    impl Backend for Fake {
        fn eval(&self, code: &str) -> EvalReport {
            if code.contains("(boom)") {
                return EvalReport {
                    error: Some("boom".into()),
                    ..Default::default()
                };
            }
            if code.contains("api-reference") {
                return EvalReport {
                    value: Some(format!("{code:?}")),
                    ..Default::default()
                };
            }
            if code.contains("function-doc") {
                return EvalReport {
                    value: Some("\"insert\\n\\nInsert text.\"".into()),
                    ..Default::default()
                };
            }
            EvalReport {
                value: Some(code.to_string()),
                messages: vec!["hello".into()],
                commands: 2,
                ..Default::default()
            }
        }
        fn buffer_text(
            &self,
            name: Option<&str>,
            lines: Option<(usize, usize)>,
            faces: bool,
        ) -> Result<String, String> {
            Ok(format!("{name:?} {lines:?} {faces}"))
        }
        fn list_buffers(&self, grouped: bool) -> Result<String, String> {
            Ok(if grouped {
                "* tab group #1 \"Default\"\n  * *scratch*".into()
            } else {
                "* *scratch*".into()
            })
        }
        fn workspace_layout(&self) -> Result<String, String> {
            Ok("tab groups: 1  (active: #1 \"Default\")".into())
        }
        fn manage_layout(&self, op: LayoutOp) -> Result<String, String> {
            Ok(format!("layout: {op:?}"))
        }
        fn messages(&self, count: usize) -> Result<String, String> {
            Ok(format!("{count} messages"))
        }
        fn press_keys(&self, keys: &str) -> Result<String, String> {
            if keys == "bogus" {
                return Err("unknown key: bogus".into());
            }
            Ok(format!("pressed {keys}"))
        }
        fn log(&self, line: String) {
            self.logs.lock().unwrap().push(line);
        }
    }

    fn call(fake: &Fake, method: &str, params: Value) -> Value {
        handle_message(
            &json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}),
            fake,
        )
        .expect("a request gets a response")
    }

    #[test]
    fn initialize_negotiates_version_and_lists_tools() {
        let fake = Fake::default();
        let r = call(
            &fake,
            "initialize",
            json!({"protocolVersion": "2025-03-26", "clientInfo": {"name": "claude-code"}}),
        );
        assert_eq!(r["id"], 7);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = call(
            &fake,
            "initialize",
            json!({"protocolVersion": "1999-01-01"}),
        );
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        assert_eq!(
            fake.logs.lock().unwrap()[0],
            "client connected: claude-code"
        );

        let tools = call(&fake, "tools/list", json!({}));
        let tool_arr = tools["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tool_arr
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "eval",
                "buffer_text",
                "list_buffers",
                "workspace_layout",
                "manage_layout",
                "messages",
                "press_keys",
                "describe",
                "api",
                "apropos"
            ]
        );
        // Every tool advertises a title and behavioral annotations.
        for t in tool_arr {
            assert!(t["title"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(t["annotations"]["readOnlyHint"].is_boolean());
            assert!(t["annotations"]["destructiveHint"].is_boolean());
        }
        assert_eq!(tool_arr[0]["annotations"]["readOnlyHint"], false);
        assert_eq!(tool_arr[0]["annotations"]["destructiveHint"], true);
        assert_eq!(tool_arr[1]["annotations"]["readOnlyHint"], true);
        assert_eq!(tool_arr[1]["annotations"]["destructiveHint"], false);
    }

    #[test]
    fn server_discover_and_stateless_meta_protocol_version() {
        let fake = Fake::default();
        let r = call(
            &fake,
            "server/discover",
            json!({
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": {"name": "modern-client"}
                }
            }),
        );
        assert_eq!(r["id"], 7);
        assert_eq!(r["result"]["supportedVersions"], json!(PROTOCOL_VERSIONS));
        assert_eq!(r["result"]["serverInfo"]["name"], "macros");
        assert_eq!(r["result"]["serverInfo"]["title"], "Macros Editor");
        assert_eq!(
            r["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "macros"
        );
        assert!(r["result"]["capabilities"]["tools"].is_object());
        assert!(r["result"]["instructions"].is_string());
        assert!(
            fake.logs
                .lock()
                .unwrap()
                .contains(&"client discovered: modern-client".to_string())
        );

        // Unsupported `_meta` protocol version returns -32022 with supported list.
        let err = call(
            &fake,
            "tools/list",
            json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2099-01-01"}}),
        );
        assert_eq!(err["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION_CODE);
        assert_eq!(err["error"]["data"]["requested"], "2099-01-01");
        assert_eq!(err["error"]["data"]["supported"], json!(PROTOCOL_VERSIONS));
    }

    #[test]
    fn notifications_get_no_response_and_unknowns_error() {
        let fake = Fake::default();
        assert!(
            handle_message(
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                &fake
            )
            .is_none()
        );
        assert_eq!(call(&fake, "bogus", json!({}))["error"]["code"], -32601);
        let r = call(&fake, "tools/call", json!({"name": "nope"}));
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn tools_route_to_the_backend() {
        let fake = Fake::default();
        let text = |r: &Value| {
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        };

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "eval", "arguments": {"code": "(+ 1 2)"}}),
        );
        assert_eq!(
            text(&r),
            "=> (+ 1 2)\n(2 editor command(s) applied)\nmessages:\n  hello"
        );
        assert_eq!(r["result"]["isError"], false);

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "eval", "arguments": {"code": "(boom)"}}),
        );
        assert_eq!(
            (text(&r).as_str(), &r["result"]["isError"]),
            ("error: boom", &json!(true))
        );

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "buffer_text", "arguments": {"buffer": "a", "end_line": 5, "faces": true}}),
        );
        assert_eq!(text(&r), "Some(\"a\") Some((0, 5)) true");

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "press_keys", "arguments": {"keys": "C-x b"}}),
        );
        assert_eq!(text(&r), "pressed C-x b");
        assert!(
            fake.logs
                .lock()
                .unwrap()
                .contains(&"press_keys: C-x b".to_string())
        );
        let r = call(
            &fake,
            "tools/call",
            json!({"name": "press_keys", "arguments": {"keys": "bogus"}}),
        );
        assert_eq!(
            (text(&r).as_str(), &r["result"]["isError"]),
            ("unknown key: bogus", &json!(true))
        );
        let r = call(&fake, "tools/call", json!({"name": "press_keys"}));
        assert_eq!(r["result"]["isError"], true);

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "describe", "arguments": {"name": "insert"}}),
        );
        assert_eq!(text(&r), "insert\n\nInsert text.");

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "api", "arguments": {"category": "sockets"}}),
        );
        assert_eq!(text(&r), "(api-reference \"sockets\" \"\")");
        let r = call(&fake, "tools/call", json!({"name": "api"}));
        assert_eq!(text(&r), "(api-reference \"\" \"\")");

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "list_buffers", "arguments": {"grouped": true}}),
        );
        assert_eq!(text(&r), "* tab group #1 \"Default\"\n  * *scratch*");
        assert_eq!(r["result"]["isError"], false);

        let r = call(&fake, "tools/call", json!({"name": "workspace_layout"}));
        assert_eq!(text(&r), "tab groups: 1  (active: #1 \"Default\")");
        assert_eq!(r["result"]["isError"], false);

        let r = call(
            &fake,
            "tools/call",
            json!({
                "name": "manage_layout",
                "arguments": {"action": "split_right", "ratio": 0.4, "buffer": "a.rs"}
            }),
        );
        assert_eq!(r["result"]["isError"], false);
        assert!(text(&r).contains("SplitRight"), "{}", text(&r));
        assert!(
            fake.logs
                .lock()
                .unwrap()
                .contains(&"manage_layout: split_right".to_string())
        );

        let r = call(
            &fake,
            "tools/call",
            json!({
                "name": "manage_layout",
                "arguments": {"action": "move_pane", "pane_id": 1, "target_pane_id": 0, "side": "bottom"}
            }),
        );
        assert_eq!(r["result"]["isError"], false);
        assert!(text(&r).contains("MovePane"), "{}", text(&r));

        // Validation errors for missing/unknown manage_layout arguments.
        for bad_args in [
            json!({}),
            json!({"action": "bogus"}),
            json!({"action": "focus_pane"}),
            json!({"action": "move_pane", "target_pane_id": 0}),
            json!({"action": "move_pane", "side": "left"}),
            json!({"action": "switch_tab_group"}),
        ] {
            let r = call(
                &fake,
                "tools/call",
                json!({"name": "manage_layout", "arguments": bad_args}),
            );
            assert_eq!(
                r["result"]["isError"], true,
                "expected error for {bad_args}"
            );
        }

        let r = call(
            &fake,
            "tools/call",
            json!({"name": "eval", "arguments": {}}),
        );
        assert_eq!(r["result"]["isError"], true);
    }

    #[test]
    fn scheme_strings_round_trip() {
        let s = "say \"hi\"\\\n\tok";
        assert_eq!(unquote(&crate::script::steel_quote(s)), s);
        assert_eq!(unquote("42"), "42");
    }

    #[test]
    fn local_host_and_token_checks() {
        assert!(
            is_local_host("127.0.0.1:7811")
                && is_local_host("localhost")
                && is_local_host("[::1]:80")
        );
        assert!(!is_local_host("evil.example:7811") && !is_local_host("127.0.0.1.evil.example"));
        assert!(
            token_matches("abc", "abc")
                && !token_matches("abd", "abc")
                && !token_matches("ab", "abc")
        );
    }

    /// Over real HTTP: auth, Host/Origin guards, and a round trip.
    #[test]
    fn http_transport_enforces_auth_and_origin() {
        let fake: Arc<dyn Backend> = Arc::new(Fake::default());
        let server = McpServer::start(0, "secret".into(), fake, false).unwrap();
        let port = server.port;
        let post = |headers: &str, body: &str| -> String {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                s,
                "POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n{headers}\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let host = format!("Host: 127.0.0.1:{port}\r\n");

        assert!(post(&host, ping).starts_with("HTTP/1.1 401"));
        assert!(
            post(&format!("{host}Authorization: Bearer wrong\r\n"), ping)
                .starts_with("HTTP/1.1 401")
        );
        let ok = post(&format!("{host}Authorization: Bearer secret\r\n"), ping);
        assert!(
            ok.starts_with("HTTP/1.1 200")
                && ok.ends_with(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
            "{ok}"
        );
        // A web page (non-local Origin) or a rebound hostname is refused even with the token.
        let auth = "Authorization: Bearer secret\r\n";
        assert!(
            post(
                &format!("{host}{auth}Origin: https://evil.example\r\n"),
                ping
            )
            .starts_with("HTTP/1.1 403")
        );
        assert!(
            post(&format!("Host: evil.example:{port}\r\n{auth}"), ping).starts_with("HTTP/1.1 403")
        );
        // Notifications are accepted with no body.
        let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(post(&format!("{host}{auth}"), note).starts_with("HTTP/1.1 202"));
        // The auth scheme name is case-insensitive.
        assert!(
            post(&format!("{host}authorization: bearer secret\r\n"), ping)
                .starts_with("HTTP/1.1 200")
        );
        server.stop();
    }

    /// Send raw bytes, return the status line (empty if the server just hung up).
    fn raw(port: u16, request: &[u8]) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(request);
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out)
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    }

    /// Nothing unauthenticated can make the server buffer much: an endless
    /// header line hits the head cap, and a big body is refused on its
    /// headers alone (401 without waiting for the 8 MiB that never comes).
    #[test]
    fn http_limits_apply_before_auth() {
        let fake: Arc<dyn Backend> = Arc::new(Fake::default());
        let server = McpServer::start(0, "secret".into(), fake, false).unwrap();
        let port = server.port;
        let host = format!("Host: 127.0.0.1:{port}\r\n");

        let mut endless = b"POST /mcp HTTP/1.1\r\nX-Pad: ".to_vec();
        endless.extend(std::iter::repeat_n(b'a', (MAX_HEAD as usize) + 1024));
        assert_eq!(raw(port, &endless), "HTTP/1.1 400 Bad Request");

        let started = Instant::now();
        let big = format!("POST /mcp HTTP/1.1\r\n{host}Content-Length: 8000000\r\n\r\n");
        assert!(raw(port, big.as_bytes()).starts_with("HTTP/1.1 401"));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "waited for the body"
        );

        let auth = "Authorization: Bearer secret\r\n";
        let no_len = format!("POST /mcp HTTP/1.1\r\n{host}{auth}\r\n");
        assert!(raw(port, no_len.as_bytes()).starts_with("HTTP/1.1 411"));
        let bad_len = format!("POST /mcp HTTP/1.1\r\n{host}{auth}Content-Length: -4\r\n\r\n");
        assert!(raw(port, bad_len.as_bytes()).starts_with("HTTP/1.1 400"));
        let too_big = format!("POST /mcp HTTP/1.1\r\n{host}{auth}Content-Length: 99999999\r\n\r\n");
        assert!(raw(port, too_big.as_bytes()).starts_with("HTTP/1.1 413"));
        let unsupported_te =
            format!("POST /mcp HTTP/1.1\r\n{host}{auth}Transfer-Encoding: compress\r\n\r\n");
        assert!(raw(port, unsupported_te.as_bytes()).starts_with("HTTP/1.1 501"));
        let bad_chunk =
            format!("POST /mcp HTTP/1.1\r\n{host}{auth}Transfer-Encoding: chunked\r\n\r\nZZZZ\r\n");
        assert!(raw(port, bad_chunk.as_bytes()).starts_with("HTTP/1.1 400"));
        let huge_chunk = format!(
            "POST /mcp HTTP/1.1\r\n{host}{auth}Transfer-Encoding: chunked\r\n\r\n900000\r\n"
        );
        assert!(raw(port, huge_chunk.as_bytes()).starts_with("HTTP/1.1 413"));
        // Half-closed truncated chunked body also returns 400 immediately.
        {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(
                s,
                "POST /mcp HTTP/1.1\r\n{host}{auth}Transfer-Encoding: chunked\r\n\r\n"
            )
            .unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            assert!(out.starts_with("HTTP/1.1 400"), "{out}");
        }
        server.stop();
    }

    #[test]
    fn http_protocol_version_headers_and_chunked_bodies() {
        let fake: Arc<dyn Backend> = Arc::new(Fake::default());
        let server = McpServer::start(0, "secret".into(), fake, false).unwrap();
        let port = server.port;
        let host = format!("Host: 127.0.0.1:{port}\r\n");
        let auth = "Authorization: Bearer secret\r\n";

        let send = |request: &str| -> String {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s.write_all(request.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };

        // 1. Valid 2026-07-28 request with matching header + _meta + Mcp-Method.
        let discover = r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;
        let ok = send(&format!(
            "POST /mcp HTTP/1.1\r\n{host}{auth}MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: server/discover\r\nContent-Length: {}\r\n\r\n{discover}",
            discover.len()
        ));
        assert!(ok.starts_with("HTTP/1.1 200 OK"), "{ok}");
        assert!(ok.contains("MCP-Protocol-Version: 2026-07-28\r\n"), "{ok}");
        assert!(ok.contains(r#""supportedVersions""#), "{ok}");

        // 2. Unsupported MCP-Protocol-Version header -> 400 + -32022 with supported versions.
        let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
        let bad_ver = send(&format!(
            "POST /mcp HTTP/1.1\r\n{host}{auth}MCP-Protocol-Version: 1999-01-01\r\nContent-Length: {}\r\n\r\n{ping}",
            ping.len()
        ));
        assert!(bad_ver.starts_with("HTTP/1.1 400 Bad Request"), "{bad_ver}");
        assert!(bad_ver.contains("-32022"), "{bad_ver}");
        assert!(bad_ver.contains("2026-07-28"), "{bad_ver}");

        // 3. Header/body version mismatch -> 400 HeaderMismatch.
        let mismatch = send(&format!(
            "POST /mcp HTTP/1.1\r\n{host}{auth}MCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\n\r\n{discover}",
            discover.len()
        ));
        assert!(
            mismatch.starts_with("HTTP/1.1 400 Bad Request") && mismatch.contains("HeaderMismatch"),
            "{mismatch}"
        );

        // 4. Mcp-Method header mismatch -> 400 HeaderMismatch.
        let bad_method = send(&format!(
            "POST /mcp HTTP/1.1\r\n{host}{auth}Mcp-Method: tools/call\r\nContent-Length: {}\r\n\r\n{ping}",
            ping.len()
        ));
        assert!(
            bad_method.starts_with("HTTP/1.1 400 Bad Request")
                && bad_method.contains("HeaderMismatch"),
            "{bad_method}"
        );

        // 5. Valid Transfer-Encoding: chunked POST succeeds.
        let (p1, p2) = ping.split_at(15);
        let chunked = format!(
            "POST /mcp HTTP/1.1\r\n{host}{auth}MCP-Protocol-Version: 2026-07-28\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{p1}\r\n{:x}\r\n{p2}\r\n0\r\n\r\n",
            p1.len(),
            p2.len()
        );
        let chunk_resp = send(&chunked);
        assert!(
            chunk_resp.starts_with("HTTP/1.1 200 OK")
                && chunk_resp.ends_with(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#),
            "{chunk_resp}"
        );

        server.stop();
    }
}
