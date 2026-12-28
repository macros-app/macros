//! JSON-RPC dispatch and MCP tool implementations.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::*;
use crate::jsonrpc::{Message, error_response as rpc_error, lenient, response as rpc_result};

fn server_info() -> Value {
    json!({
        "name": "macros",
        "title": "Macros Editor",
        "version": env!("CARGO_PKG_VERSION"),
    })
}

fn server_capabilities() -> Value {
    json!({
        "tools": { "listChanged": false },
        "resources": { "subscribe": false, "listChanged": false },
    })
}

/// Extract `params._meta["io.modelcontextprotocol/protocolVersion"]` when present.
pub(super) fn meta_protocol_version(params: &Value) -> Option<&str> {
    params
        .get("_meta")
        .and_then(|m| m.get(META_PROTOCOL_VERSION))
        .and_then(Value::as_str)
}

/// Answer one JSON-RPC message; `None` for a notification (no `id`).
pub fn handle_message(message: &Value, backend: &dyn Backend) -> Option<Value> {
    let (id, method, params) = match Message::from(message.clone()) {
        Message::Request { id, method, params } => (id, method, params),
        // We never send requests, so a "response" is a request missing its method.
        Message::Response { id, .. } => {
            return Some(rpc_error(id, -32600, "invalid request: no method"));
        }
        Message::Notification { .. } => return None,
        // Not a JSON-RPC object at all: JSON-RPC says answer with a null id.
        Message::Invalid => return Some(rpc_error(Value::Null, -32600, "invalid request")),
    };
    if let Some(ver) = meta_protocol_version(&params)
        && !is_supported_version(ver)
    {
        return Some(unsupported_version_error(id, ver));
    }
    Some(match method.as_str() {
        "server/discover" => {
            let client = params
                .get("_meta")
                .and_then(|m| m.get("io.modelcontextprotocol/clientInfo"))
                .or_else(|| params.get("clientInfo"))
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str);
            match client {
                Some(name) => backend.log(format!("client discovered: {name}")),
                None => backend.log("client discovered".into()),
            }
            let info = server_info();
            rpc_result(
                id,
                json!({
                    "supportedVersions": PROTOCOL_VERSIONS,
                    "serverInfo": info,
                    "capabilities": server_capabilities(),
                    "instructions": INSTRUCTIONS,
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": server_info(),
                    },
                }),
            )
        }
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| is_supported_version(v))
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            backend.log(format!(
                "client connected: {}",
                params["clientInfo"]["name"].as_str().unwrap_or("unknown")
            ));
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": server_capabilities(),
                    "serverInfo": server_info(),
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({"tools": tool_definitions()})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(name, &args, backend) {
                Some((text, is_error)) => rpc_result(
                    id,
                    json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
                ),
                None => rpc_error(id, -32602, &format!("unknown tool: {name}")),
            }
        }
        "resources/list" => rpc_result(id, json!({"resources": resources::resource_definitions()})),
        "resources/templates/list" => rpc_result(
            id,
            json!({"resourceTemplates": resources::resource_template_definitions()}),
        ),
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                return Some(rpc_error(id, -32602, "missing argument: uri"));
            };
            match resources::read_resource(uri, backend) {
                Ok((mime_type, text)) => rpc_result(
                    id,
                    json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": mime_type,
                            "text": text,
                        }]
                    }),
                ),
                Err((code, msg)) => rpc_error(id, code, &msg),
            }
        }
        _ => rpc_error(id, -32601, &format!("method not found: {method}")),
    })
}

const INSTRUCTIONS: &str = "This server is a live Macros editor (an Emacs-style editor \
scripted in Steel Scheme). Prefer structured tools over `eval` for everyday actions: \
`workspace_layout`, `list_buffers`, `buffer_text` (supports `start_line`/`end_line` or \
`tail_lines`), and `messages` to inspect state; `manage_layout` to split (with `new_buffer`, \
`file`, `buffer`, or `terminal`), focus, zoom, move, or close panes and manage tab groups; \
`manage_buffer` to create, open_file, switch, save, kill, or rename buffers. Embedded Macros \
terminals export `MACROS_TERM_ID` and `MACROS_TAB_GROUP_ID`; when acting on \"this \
buffer/pane/tab group\" from inside a Macros terminal, pass `terminal_id` (from \
`$MACROS_TERM_ID`, optionally with `tab_group_id` from `$MACROS_TAB_GROUP_ID` as \
fallback) to `manage_layout` or `manage_buffer` so mutations target your own tab group in \
the background without stealing focus if the user switched tab groups. Use `eval` \
to run Steel in the running editor — define or redefine functions, call commands like \
(plot-demo), inspect state — and `press_keys` to type keys into the window as a user would. \
Read MCP resource `macros://guides/cookbook` for idiomatic Steel recipes and gotchas \
(live snapshots are also exposed as `macros://layout`, `macros://buffers`, \
`macros://messages`, and `macros://buffer/{name}`). Before writing package code, call `api` \
(supports `category`, `search`, `primitives_only`, and `limit`); `describe` and `apropos` \
look up single names (including built-in Rust commands). Buffer and overlay positions are \
BYTE offsets; callbacks must name a global function ('symbol or \"string\"), not a lambda.";

/// Behavioral hints advertised in `tools/list` (`annotations`) so MCP clients
/// can safely auto-approve read-only inspection calls while gating mutations.
#[derive(Clone, Copy)]
struct ToolAnnotations {
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
}

const READ_ONLY: ToolAnnotations = ToolAnnotations {
    read_only: true,
    destructive: false,
    idempotent: true,
    open_world: false,
};

/// One MCP tool: what `tools/list` advertises and the handler `tools/call`
/// runs. [`TOOLS`] is the single list of them.
struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    annotations: ToolAnnotations,
    input_schema: fn() -> Value,
    /// Run with the call's `arguments`: `(text, is_error)`.
    run: fn(&Value, &dyn Backend) -> (String, bool),
}

/// Every tool, in the order `tools/list` reports them.
const TOOLS: &[Tool] = &[
    Tool {
        name: "eval",
        title: "Evaluate Scheme",
        description: "Evaluate Steel Scheme code in the live editor and return the printed \
        value of the last form, any error, and echo-area messages it produced. Editor \
        commands it queues (insert, render-buffer, set-option, …) are applied. Can \
        redefine functions in a running package — the main package-development loop.",
        annotations: ToolAnnotations {
            read_only: false,
            destructive: true,
            idempotent: false,
            open_world: true,
        },
        input_schema: || {
            json!({
                "type": "object",
                "properties": {"code": {"type": "string", "description": "Steel source; may hold several forms."}},
                "required": ["code"]
            })
        },
        run: eval_tool,
    },
    Tool {
        name: "buffer_text",
        title: "Read Buffer Text",
        description: "A buffer's text plus its name, file, major mode, point and modified \
        flag. Defaults to the current buffer. Optionally slice by `start_line`/`end_line` \
        or read the last N lines with `tail_lines`, and include overlay face spans (byte \
        offsets) with `faces`. A terminal buffer reports its actual terminal line/byte \
        counts and scrollback text. A grid (CSV/TSV/.xlsx) buffer shows its cells instead: \
        tab-separated rows under column letters (the line range or `tail_lines` picks rows; \
        1000 by default; a row a filter hides is marked `(hidden)`), the cursor and sheet, \
        then its formulas, and with `faces` its hand-set formatting. A hex buffer shows \
        byte length, cursor offset, and hex+ASCII dump rows (the line range or `tail_lines` \
        picks rows).",
        annotations: READ_ONLY,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "buffer": {"type": "string", "description": "Buffer name; omit for the current buffer."},
                    "start_line": {"type": "integer", "minimum": 0, "description": "First line, 0-based."},
                    "end_line": {"type": "integer", "minimum": 0, "description": "End line, exclusive."},
                    "tail_lines": {"type": "integer", "minimum": 1, "description": "Return only the last N lines/rows (cannot be combined with start_line or end_line)."},
                    "faces": {"type": "boolean", "description": "Include overlay face spans."}
                }
            })
        },
        run: buffer_text_tool,
    },
    Tool {
        name: "list_buffers",
        title: "List Open Buffers",
        description: "Every open buffer with its major mode and file; the current buffer is \
        marked with *. Set `grouped` to true to organize buffers by workspace tab group with \
        modified, unread-completion, and running-command indicators.",
        annotations: READ_ONLY,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "grouped": {
                        "type": "boolean",
                        "description": "Group buffers under their workspace tab groups with status flags."
                    }
                }
            })
        },
        run: list_buffers_tool,
    },
    Tool {
        name: "workspace_layout",
        title: "Inspect Workspace Layout",
        description: "Live synchronous snapshot of every workspace tab group (ID, title-bar \
        label, active flag, zoomed pane), each group's split tree (horizontal/vertical axes \
        and ratios) and panes (pane ID, buffer name, modes, file, selected/modified/zoomed/\
        unread/running status, and terminal `term_id`/`cwd`/`title`), plus any unattached \
        open buffers.",
        annotations: READ_ONLY,
        input_schema: || json!({"type": "object", "properties": {}}),
        run: workspace_layout_tool,
    },
    Tool {
        name: "manage_layout",
        title: "Manage Panes and Tab Groups",
        description: "Arrange split panes and workspace tab groups without arbitrary Scheme \
        evaluation, returning the updated workspace layout. Actions: `split_right`, \
        `split_below` (optional `pane_id`, `ratio` in 0.1..0.9, `buffer` name, \
        `new_buffer: true` to create a fresh empty buffer optionally named by `buffer`, \
        `file` path to open in the new split, or `terminal: true`), `close_pane` \
        (optional `pane_id`), `close_other_panes`, `focus_pane` (`pane_id`, `direction`: \
        left/right/up/down/next/previous, or `terminal_id`), `toggle_zoom` (optional \
        `pane_id`), `move_pane` (`target_pane_id`, `side`: left/right/top/bottom, optional \
        source `pane_id`), `balance`, `new_tab_group`, `switch_tab_group` (`tab_group_id`, \
        `terminal_id`, or `direction`: next/previous, optional `pane_id` or `buffer`), \
        `close_tab_group` (optional `tab_group_id`). Pane actions accept optional \
        `tab_group_id` and/or `terminal_id` (from `$MACROS_TERM_ID` / \
        `$MACROS_TAB_GROUP_ID`) to run inside that tab group in the background without \
        switching the user's active tab group.",
        annotations: ToolAnnotations {
            read_only: false,
            destructive: false,
            idempotent: false,
            open_world: false,
        },
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "split_right",
                            "split_below",
                            "close_pane",
                            "close_other_panes",
                            "focus_pane",
                            "toggle_zoom",
                            "move_pane",
                            "balance",
                            "new_tab_group",
                            "switch_tab_group",
                            "close_tab_group"
                        ],
                        "description": "Layout operation to perform."
                    },
                    "pane_id": {"type": "integer", "minimum": 0, "description": "Pane ID to target (defaults to the `terminal_id` pane when given, otherwise the tab group's selected pane)."},
                    "target_pane_id": {"type": "integer", "minimum": 0, "description": "Destination pane ID for `move_pane`."},
                    "tab_group_id": {"type": "integer", "minimum": 0, "description": "Workspace tab group ID to target. For pane actions, runs in that tab group in the background without stealing focus; also used by `switch_tab_group` and `close_tab_group`."},
                    "terminal_id": {"type": "integer", "minimum": 0, "description": "Embedded terminal ID (from `$MACROS_TERM_ID` or `workspace_layout`'s `term_id`). Resolves live to whichever tab group and pane currently display that terminal (defaulting `pane_id` to that pane, and falling back to `tab_group_id` if unattached)."},
                    "direction": {
                        "type": "string",
                        "enum": ["left", "right", "up", "down", "next", "previous"],
                        "description": "Directional move for `focus_pane` (left/right/up/down/next/previous) or `switch_tab_group` (next/previous)."
                    },
                    "side": {
                        "type": "string",
                        "enum": ["left", "right", "top", "bottom"],
                        "description": "Target edge for `move_pane`."
                    },
                    "ratio": {"type": "number", "minimum": 0.1, "maximum": 0.9, "description": "Split fraction kept by the original pane (0.1..0.9)."},
                    "buffer": {"type": "string", "description": "Existing buffer name to display in the new split or focus in the target tab group (or the name for the new buffer when `new_buffer` is true)."},
                    "new_buffer": {"type": "boolean", "description": "Create a brand-new empty buffer in the new split for `split_right`/`split_below` (like `:vnew`/`:new`)."},
                    "file": {"type": "string", "description": "File path to open in the new split for `split_right`/`split_below`."},
                    "terminal": {"type": "boolean", "description": "Open a fresh terminal in the new split for `split_right`/`split_below`."}
                },
                "required": ["action"]
            })
        },
        run: manage_layout_tool,
    },
    Tool {
        name: "manage_buffer",
        title: "Manage Buffers",
        description: "Create, open, switch, save, kill, or rename buffers without arbitrary \
        Scheme evaluation. Actions: `create` (optional `name`, `content`, `major_mode`, \
        `switch` default true), `open_file` (`path`, optional `other_window`), `switch` \
        (`buffer`, optional `pane_id`), `save` (optional `buffer`, defaults to active \
        buffer), `kill` (optional `buffer`, defaults to active buffer), `rename` \
        (`new_name`, optional `buffer`, defaults to active buffer). `create`, `open_file`, \
        and `switch` also accept optional `tab_group_id` and/or `terminal_id` to target a \
        tab group in the background without stealing focus.",
        annotations: ToolAnnotations {
            read_only: false,
            destructive: true,
            idempotent: false,
            open_world: false,
        },
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "open_file", "switch", "save", "kill", "rename"],
                        "description": "Buffer operation to perform."
                    },
                    "name": {"type": "string", "description": "Buffer name for `create` (defaults to `[No Name]` / `[No Name]<N>`)."},
                    "content": {"type": "string", "description": "Initial text content for `create`."},
                    "major_mode": {"type": "string", "description": "Optional major mode name for `create`."},
                    "switch": {"type": "boolean", "description": "For `create`, whether to switch the target tab group's selected pane to the new buffer (default true)."},
                    "path": {"type": "string", "description": "File path to open for `open_file`."},
                    "other_window": {"type": "boolean", "description": "For `open_file`, open in another window (splitting if needed)."},
                    "buffer": {"type": "string", "description": "Target buffer name for `switch`, `save`, `kill`, or `rename`."},
                    "pane_id": {"type": "integer", "minimum": 0, "description": "Optional pane ID to focus before switching for `switch`."},
                    "tab_group_id": {"type": "integer", "minimum": 0, "description": "Optional workspace tab group ID for `create`, `open_file`, or `switch` (runs in the background without stealing focus)."},
                    "terminal_id": {"type": "integer", "minimum": 0, "description": "Optional embedded terminal ID (from `$MACROS_TERM_ID`) to resolve the target tab group live for `create`, `open_file`, or `switch` (falls back to `tab_group_id` if unattached)."},
                    "new_name": {"type": "string", "description": "New buffer name for `rename`."}
                },
                "required": ["action"]
            })
        },
        run: manage_buffer_tool,
    },
    Tool {
        name: "messages",
        title: "Read Messages Log",
        description: "Recent echo-area messages (the *Messages* log), oldest first. Errors from \
        async callbacks and hooks land here.",
        annotations: READ_ONLY,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {"count": {"type": "integer", "minimum": 1, "description": "How many (default 50)."}}
            })
        },
        run: messages_tool,
    },
    Tool {
        name: "press_keys",
        title: "Press Keys in Window",
        description: "Press keys in the editor's window exactly as if typed: each keystroke \
        goes through the window's key dispatch (OS-key actions like RET/DEL/arrows, then \
        the editor's modal layers and keymaps, then text input), and the editor settles \
        (Scheme commands finish) before the next one. Returns the modal state, point, the \
        current line, any pending prefix, an open minibuffer or Helm prompt, and the \
        messages the keys echoed. Notation: space-separated keys, Emacs-style (`C-x C-f`, \
        `M-x`, `C-M-a`, `s-v` for Cmd, `RET`, `SPC`, `TAB`, `ESC`, `DEL`, `<left>`, `<f1>`) \
        or gpui-style (`ctrl-x`, `alt-f`, `cmd-v`, `shift-tab`, `enter`, `escape`). A \
        single character is that key (`A` is shift-a). A double-quoted string types each \
        of its characters (`\"hello world\"`). Keys go wherever the window's focus is, \
        as a user's would.",
        annotations: ToolAnnotations {
            read_only: false,
            destructive: true,
            idempotent: false,
            open_world: false,
        },
        input_schema: || {
            json!({
                "type": "object",
                "properties": {"keys": {"type": "string", "description": "Keys to press, e.g. \"C-x b\" or \"i \\\"hi\\\" ESC d d\"."}},
                "required": ["keys"]
            })
        },
        run: press_keys_tool,
    },
    Tool {
        name: "describe",
        title: "Describe Symbol or Option",
        description: "Documentation for a Scheme function, command, or editor option by name.",
        annotations: READ_ONLY,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"]
            })
        },
        run: describe_tool,
    },
    Tool {
        name: "api",
        title: "Browse Package API Reference",
        description: "The package-API reference. No arguments: an index of every Rust \
        primitive category (buffers, overlays, processes, http, sockets, sqlite, git, …) \
        and bundled Scheme library module. `category` (e.g. \"sockets\" or \"lib/core\"): \
        each function's signature with argument/return types and its doc. `search`: words \
        matched against names, signatures and docs (within `category` if given). Set \
        `primitives_only: true` to exclude internal `lib/*` Scheme helpers, and `limit` to \
        cap the number of returned entries. Use it to find what to build a package on \
        before reading source.",
        annotations: READ_ONLY,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "category": {"type": "string", "description": "A category from the index; omit for the index or to search everything."},
                    "search": {"type": "string", "description": "Space-separated words; all must match."},
                    "primitives_only": {"type": "boolean", "description": "Search/list only Rust primitives, skipping bundled lib/* Scheme library helpers."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Maximum number of matching entries to include."}
                }
            })
        },
        run: api_tool,
    },
    Tool {
        name: "apropos",
        title: "Search Symbols and Docs",
        description: "Search function, command, and option names and their documentation. \
        Every space-separated word must match.",
        annotations: READ_ONLY,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {"pattern": {"type": "string"}},
                "required": ["pattern"]
            })
        },
        run: apropos_tool,
    },
];

/// The tool names, in [`TOOLS`] order (for the `mcp-server-info` summary).
pub fn tool_names() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().map(|t| t.name)
}

fn tool_definitions() -> Value {
    TOOLS
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "title": t.title,
                "description": t.description,
                "inputSchema": (t.input_schema)(),
                "annotations": {
                    "title": t.title,
                    "readOnlyHint": t.annotations.read_only,
                    "destructiveHint": t.annotations.destructive,
                    "idempotentHint": t.annotations.idempotent,
                    "openWorldHint": t.annotations.open_world,
                },
            })
        })
        .collect()
}

/// Run a tool: `(text, is_error)`, or `None` for an unknown tool name.
fn call_tool(name: &str, args: &Value, backend: &dyn Backend) -> Option<(String, bool)> {
    TOOLS
        .iter()
        .find(|t| t.name == name)
        .map(|t| (t.run)(args, backend))
}

/// A tool's `arguments` as `T`. Lenient like the protocol's clients expect:
/// a missing or ill-typed argument is just absent (see [`lenient`]), and
/// anything but an object means no arguments at all.
fn parse_args<T: DeserializeOwned + Default>(args: &Value) -> T {
    if args.is_object() {
        T::deserialize(args).unwrap_or_default()
    } else {
        T::default()
    }
}

/// A backend result as a tool reply.
fn reply(result: Result<String, String>) -> (String, bool) {
    match result {
        Ok(text) => (text, false),
        Err(e) => (e, true),
    }
}

fn missing(argument: &str) -> (String, bool) {
    (format!("missing argument: {argument}"), true)
}

#[derive(Deserialize, Default)]
struct EvalArgs {
    #[serde(default, deserialize_with = "lenient")]
    code: Option<String>,
}

fn eval_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let Some(code) = parse_args::<EvalArgs>(args).code else {
        return missing("code");
    };
    backend.log(format!("eval: {}", one_line(&code, 120)));
    format_eval(&backend.eval(&code))
}

#[derive(Deserialize, Default)]
struct BufferTextArgs {
    #[serde(default, deserialize_with = "lenient")]
    buffer: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    start_line: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    end_line: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    tail_lines: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    faces: Option<bool>,
}

fn buffer_text_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let args: BufferTextArgs = parse_args(args);
    if args.tail_lines.is_some() && (args.start_line.is_some() || args.end_line.is_some()) {
        return (
            "`tail_lines` cannot be combined with `start_line` or `end_line`".into(),
            true,
        );
    }
    let tail_lines = match args.tail_lines {
        Some(0) => return ("`tail_lines` must be at least 1".into(), true),
        Some(n) => Some(n as usize),
        None => None,
    };
    let lines = match (args.start_line, args.end_line) {
        (None, None) => None,
        (s, e) => Some((
            s.map_or(0, |n| n as usize),
            e.map_or(usize::MAX, |n| n as usize),
        )),
    };
    reply(backend.buffer_text(
        args.buffer.as_deref(),
        lines,
        tail_lines,
        args.faces.unwrap_or(false),
    ))
}

#[derive(Deserialize, Default)]
struct ListBuffersArgs {
    #[serde(default, deserialize_with = "lenient")]
    grouped: Option<bool>,
}

fn list_buffers_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let grouped = parse_args::<ListBuffersArgs>(args).grouped.unwrap_or(false);
    reply(backend.list_buffers(grouped))
}

fn workspace_layout_tool(_args: &Value, backend: &dyn Backend) -> (String, bool) {
    reply(backend.workspace_layout())
}

#[derive(Deserialize, Default)]
struct ManageLayoutArgs {
    #[serde(default, deserialize_with = "lenient")]
    action: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pane_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    target_pane_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    tab_group_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    terminal_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    direction: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    side: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    ratio: Option<f64>,
    #[serde(default, deserialize_with = "lenient")]
    buffer: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    new_buffer: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    file: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    terminal: Option<bool>,
}

fn validate_split_target(
    terminal: bool,
    new_buffer: bool,
    file: &Option<String>,
    buffer: &Option<String>,
) -> Result<(), String> {
    if terminal && (new_buffer || file.is_some() || buffer.is_some()) {
        return Err(
            "`terminal: true` cannot be combined with `new_buffer`, `file`, or `buffer`".into(),
        );
    }
    if file.is_some() && (new_buffer || buffer.is_some()) {
        return Err("`file` cannot be combined with `new_buffer` or `buffer`".into());
    }
    Ok(())
}

fn manage_layout_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let args: ManageLayoutArgs = parse_args(args);
    let Some(action) = args.action else {
        return missing("action");
    };
    let ratio = args.ratio.filter(|r| r.is_finite()).map(|r| r as f32);
    let terminal = args.terminal.unwrap_or(false);
    let new_buffer = args.new_buffer.unwrap_or(false);
    let target = super::TabGroupTarget {
        tab_group_id: args.tab_group_id,
        terminal_id: args.terminal_id,
    };
    let op = match action.trim() {
        "split_right" => {
            if let Err(e) = validate_split_target(terminal, new_buffer, &args.file, &args.buffer) {
                return (e, true);
            }
            LayoutOp::SplitRight {
                pane_id: args.pane_id.map(|n| n as usize),
                ratio,
                buffer: args.buffer,
                new_buffer,
                file: args.file,
                terminal,
                target,
            }
        }
        "split_below" => {
            if let Err(e) = validate_split_target(terminal, new_buffer, &args.file, &args.buffer) {
                return (e, true);
            }
            LayoutOp::SplitBelow {
                pane_id: args.pane_id.map(|n| n as usize),
                ratio,
                buffer: args.buffer,
                new_buffer,
                file: args.file,
                terminal,
                target,
            }
        }
        "close_pane" => LayoutOp::ClosePane {
            pane_id: args.pane_id.map(|n| n as usize),
            target,
        },
        "close_other_panes" => LayoutOp::CloseOtherPanes { target },
        "focus_pane" => {
            if args.pane_id.is_none() && args.direction.is_none() && args.terminal_id.is_none() {
                return (
                    "focus_pane requires `pane_id`, `direction`, or `terminal_id`".to_string(),
                    true,
                );
            }
            LayoutOp::FocusPane {
                pane_id: args.pane_id.map(|n| n as usize),
                direction: args.direction,
                target,
            }
        }
        "toggle_zoom" => LayoutOp::ToggleZoom {
            pane_id: args.pane_id.map(|n| n as usize),
            target,
        },
        "move_pane" => {
            let Some(target_pane) = args.target_pane_id else {
                return missing("target_pane_id");
            };
            let Some(side) = args.side else {
                return missing("side");
            };
            LayoutOp::MovePane {
                pane_id: args.pane_id.map(|n| n as usize),
                target_pane_id: target_pane as usize,
                side,
                target,
            }
        }
        "balance" => LayoutOp::Balance { target },
        "new_tab_group" => LayoutOp::NewTabGroup,
        "switch_tab_group" => {
            if args.tab_group_id.is_none() && args.terminal_id.is_none() && args.direction.is_none()
            {
                return (
                    "switch_tab_group requires `tab_group_id`, `terminal_id`, or `direction`"
                        .to_string(),
                    true,
                );
            }
            LayoutOp::SwitchTabGroup {
                tab_group_id: args.tab_group_id,
                terminal_id: args.terminal_id,
                direction: args.direction,
                pane_id: args.pane_id.map(|n| n as usize),
                buffer: args.buffer,
            }
        }
        "close_tab_group" => LayoutOp::CloseTabGroup {
            tab_group_id: args.tab_group_id,
        },
        other => return (format!("unknown layout action: {other}"), true),
    };
    backend.log(format!("manage_layout: {}", op.action_name()));
    reply(backend.manage_layout(op))
}

#[derive(Deserialize, Default)]
struct ManageBufferArgs {
    #[serde(default, deserialize_with = "lenient")]
    action: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    content: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    major_mode: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    switch: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    path: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    other_window: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    buffer: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pane_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    tab_group_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    terminal_id: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    new_name: Option<String>,
}

fn manage_buffer_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let args: ManageBufferArgs = parse_args(args);
    let Some(action) = args.action else {
        return missing("action");
    };
    let target = super::TabGroupTarget {
        tab_group_id: args.tab_group_id,
        terminal_id: args.terminal_id,
    };
    let op = match action.trim() {
        "create" => BufferOp::Create {
            name: args.name,
            content: args.content,
            major_mode: args.major_mode,
            switch: args.switch.unwrap_or(true),
            target,
        },
        "open_file" => {
            let Some(path) = args.path.filter(|p| !p.trim().is_empty()) else {
                return missing("path");
            };
            BufferOp::OpenFile {
                path,
                other_window: args.other_window.unwrap_or(false),
                target,
            }
        }
        "switch" => {
            let Some(buffer) = args.buffer.filter(|b| !b.is_empty()) else {
                return missing("buffer");
            };
            BufferOp::Switch {
                buffer,
                pane_id: args.pane_id.map(|n| n as usize),
                target,
            }
        }
        "save" => BufferOp::Save {
            buffer: args.buffer,
        },
        "kill" => BufferOp::Kill {
            buffer: args.buffer,
        },
        "rename" => {
            let Some(new_name) = args.new_name.filter(|n| !n.trim().is_empty()) else {
                return missing("new_name");
            };
            BufferOp::Rename {
                buffer: args.buffer,
                new_name,
            }
        }
        other => return (format!("unknown buffer action: {other}"), true),
    };
    backend.log(format!("manage_buffer: {}", op.action_name()));
    reply(backend.manage_buffer(op))
}

#[derive(Deserialize, Default)]
struct MessagesArgs {
    #[serde(default, deserialize_with = "lenient")]
    count: Option<u64>,
}

fn messages_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let count = parse_args::<MessagesArgs>(args)
        .count
        .map_or(50, |n| n as usize);
    reply(backend.messages(count.clamp(1, 10_000)))
}

#[derive(Deserialize, Default)]
struct PressKeysArgs {
    #[serde(default, deserialize_with = "lenient")]
    keys: Option<String>,
}

fn press_keys_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let Some(keys) = parse_args::<PressKeysArgs>(args).keys else {
        return missing("keys");
    };
    backend.log(format!("press_keys: {}", one_line(&keys, 120)));
    reply(backend.press_keys(&keys))
}

#[derive(Deserialize, Default)]
struct DescribeArgs {
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
}

fn describe_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let Some(name) = parse_args::<DescribeArgs>(args).name else {
        return missing("name");
    };
    let s = crate::script::steel_quote(&name);
    reply(scheme_text(
        backend,
        &format!(
            "(if (member {s} (option-list))
                 (string-append {s} \"\\n\\nEditor option. Current value: \"
                                (option-display (get-option {s})))
                 (let ((doc (function-doc {s})))
                   (string-append {s} \"\\n\\n\"
                                  (if (equal? doc \"\") \"(no documentation)\" doc))))"
        ),
    ))
}

#[derive(Deserialize, Default)]
struct ApiArgs {
    #[serde(default, deserialize_with = "lenient")]
    category: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    search: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    primitives_only: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    limit: Option<u64>,
}

fn api_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let args: ApiArgs = parse_args(args);
    let primitives_only = args.primitives_only.unwrap_or(false);
    let limit = args.limit.filter(|&n| n > 0);
    let cat = crate::script::steel_quote(args.category.as_deref().unwrap_or(""));
    let search = crate::script::steel_quote(args.search.as_deref().unwrap_or(""));
    let expr = if !primitives_only && limit.is_none() {
        format!("(api-reference {cat} {search})")
    } else {
        format!(
            "(api-reference-filtered {cat} {search} {} {})",
            if primitives_only { "#t" } else { "#f" },
            limit.unwrap_or(0)
        )
    };
    reply(scheme_text(backend, &expr))
}

#[derive(Deserialize, Default)]
struct AproposArgs {
    #[serde(default, deserialize_with = "lenient")]
    pattern: Option<String>,
}

fn apropos_tool(args: &Value, backend: &dyn Backend) -> (String, bool) {
    let Some(pattern) = parse_args::<AproposArgs>(args).pattern else {
        return missing("pattern");
    };
    reply(scheme_text(
        backend,
        &format!(
            "(let ((m (apropos-matches {}))) (if (null? m) \"no matches\" (join-lines (map apropos-row m))))",
            crate::script::steel_quote(&pattern)
        ),
    ))
}

/// Evaluate a Scheme expression that returns a string, and unquote it.
fn scheme_text(backend: &dyn Backend, expr: &str) -> Result<String, String> {
    let report = backend.eval(expr);
    if let Some(e) = report.error {
        return Err(e);
    }
    Ok(report.value.as_deref().map(unquote).unwrap_or_default())
}

fn format_eval(report: &EvalReport) -> (String, bool) {
    let mut out = String::new();
    match (&report.error, &report.value) {
        (Some(e), _) => out.push_str(&format!("error: {e}")),
        (None, Some(v)) => out.push_str(&format!("=> {v}")),
        (None, None) => out.push_str("=> (no value)"),
    }
    if report.commands > 0 {
        out.push_str(&format!(
            "\n({} editor command(s) applied)",
            report.commands
        ));
    }
    if !report.messages.is_empty() {
        out.push_str("\nmessages:");
        for m in &report.messages {
            out.push_str("\n  ");
            out.push_str(m);
        }
    }
    (out, report.error.is_some())
}

/// The inverse of Steel's printed string form (`"a\nb"` → `a` newline `b`);
/// anything that isn't a quoted string comes back unchanged.
pub(super) fn unquote(printed: &str) -> String {
    let Some(inner) = printed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return printed.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// First line of `s`, cut to `max` chars, for log lines.
fn one_line(s: &str, max: usize) -> String {
    let first = s.trim().lines().next().unwrap_or("");
    let cut: String = first.chars().take(max).collect();
    if cut.len() < s.trim().len() {
        format!("{cut} …")
    } else {
        cut
    }
}
