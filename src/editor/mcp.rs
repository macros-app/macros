//! Editor side of the MCP server (src/mcp.rs): starting and stopping it from
//! the `mcp-server*` options, and answering its requests on the foreground.
//!
//! Server threads evaluate Scheme directly on the engine thread (so a long
//! `eval` never blocks the UI) and send everything that needs editor state
//! here as [`McpRequest`]s, each with a reply channel the thread blocks on.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use gpui::{AsyncApp, Context, Keystroke, Task, WeakEntity};

use super::panes::Dir;
use super::*;
use crate::mcp::{Backend, BufferOp, EvalReport, LayoutOp, McpServer, TabGroupTarget};

/// Work a server thread needs done on the editor's foreground.
pub(crate) enum McpRequest {
    /// Publish point/buffer to the engine snapshot before an eval reads it.
    PublishPoint(Sender<()>),
    /// Apply an eval's commands; reply with the messages they echoed.
    Apply(Vec<EditorCommand>, Sender<Vec<String>>),
    BufferText {
        name: Option<String>,
        terminal_id: Option<u64>,
        lines: Option<(usize, usize)>,
        tail_lines: Option<usize>,
        faces: bool,
        reply: Sender<Result<String, String>>,
    },
    ListBuffers {
        grouped: bool,
        reply: Sender<Result<String, String>>,
    },
    WorkspaceLayout(Sender<Result<String, String>>),
    ManageLayout(LayoutOp, Sender<Result<String, String>>),
    ManageBuffer(BufferOp, Sender<Result<String, String>>),
    Messages(usize, Sender<Result<String, String>>),
    ThemePalette(Sender<Result<String, String>>),
    /// Dispatch one keystroke through the editor's window.
    PressKey(Keystroke, Sender<Result<(), String>>),
    /// What `press_keys` reports, read after its keys settle.
    KeyState(Sender<KeyState>),
    Log(String),
}

/// The editor's state as `press_keys` reports it. Also its settle check: keys
/// are done once two reads in a row (with the engine drained between) agree.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct KeyState {
    buffer: String,
    modes: String,
    /// `emacs`, or the evil/helix state (`evil normal`, `helix insert`, …).
    state: String,
    point: usize,
    line: usize,
    column: usize,
    current_line: String,
    /// A hash of the buffer text, to say whether the keys changed it.
    text_hash: u64,
    /// The keys of an unfinished prefix sequence (`C-x` …).
    pending: String,
    minibuffer: Option<String>,
    helm: Option<String>,
    transient: Option<String>,
    echo_area: String,
    echo_count: usize,
    tab_group_id: u64,
    tab_group_label: String,
    tab_group_count: usize,
    pane_id: usize,
    pane_count: usize,
    zoomed_pane: Option<usize>,
    pending_opens: usize,
}

#[cfg(test)]
impl KeyState {
    pub(super) fn state(&self) -> &str {
        &self.state
    }
    /// `(point, line, column)`.
    pub(super) fn position(&self) -> (usize, usize, usize) {
        (self.point, self.line, self.column)
    }
    pub(super) fn current_line(&self) -> &str {
        &self.current_line
    }
    pub(super) fn pending(&self) -> &str {
        &self.pending
    }
    /// The open minibuffer's or Helm's prompt and input.
    pub(super) fn prompt(&self) -> Option<&str> {
        self.minibuffer.as_deref().or(self.helm.as_deref())
    }
}

/// Longest wait for one keystroke's effects to settle, in engine round trips.
const SETTLE_ROUNDS: usize = 20;
/// Most messages a `press_keys` report lists.
const KEY_MESSAGES_CAP: usize = 50;

/// A running server plus the foreground task draining its requests.
pub(crate) struct McpState {
    server: McpServer,
    token: String,
    _drain: Task<()>,
}

/// The [`Backend`] the server threads use: the engine directly, and the
/// editor through the request channel.
struct EditorBackend {
    engine: crate::script::ActionHandle,
    tx: futures::channel::mpsc::UnboundedSender<McpRequest>,
}

impl EditorBackend {
    /// Send a request to the foreground and wait for its reply. `None` if the
    /// editor is gone or wedged (30 s).
    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> McpRequest) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.tx.unbounded_send(make(tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(30)).ok()
    }
}

const EDITOR_GONE: &str = "the editor did not respond";

impl Backend for EditorBackend {
    fn eval(&self, code: &str) -> EvalReport {
        self.ask(McpRequest::PublishPoint);
        let (commands, value, mut error) = self.engine.eval_sync(code);
        let mut count = commands.len();
        let mut messages = Vec::new();
        if count > 0 {
            match self.ask(|tx| McpRequest::Apply(commands, tx)) {
                Some(applied) => messages = applied,
                None => {
                    // Timed out or the server was stopped mid-request: don't
                    // claim the commands took effect.
                    count = 0;
                    let note =
                        format!("{EDITOR_GONE}; its editor commands were not confirmed applied");
                    error = Some(match error {
                        Some(e) => format!("{e}\n{note}"),
                        None => note,
                    });
                }
            }
        }
        EvalReport {
            value,
            error,
            messages,
            commands: count,
        }
    }

    fn buffer_text(
        &self,
        name: Option<&str>,
        terminal_id: Option<u64>,
        lines: Option<(usize, usize)>,
        tail_lines: Option<usize>,
        faces: bool,
    ) -> Result<String, String> {
        self.ask(|reply| McpRequest::BufferText {
            name: name.map(str::to_string),
            terminal_id,
            lines,
            tail_lines,
            faces,
            reply,
        })
        .unwrap_or_else(|| Err(EDITOR_GONE.into()))
    }

    fn list_buffers(&self, grouped: bool) -> Result<String, String> {
        self.ask(|reply| McpRequest::ListBuffers { grouped, reply })
            .unwrap_or_else(|| Err(EDITOR_GONE.into()))
    }

    fn workspace_layout(&self) -> Result<String, String> {
        self.ask(McpRequest::WorkspaceLayout)
            .unwrap_or_else(|| Err(EDITOR_GONE.into()))
    }

    fn manage_layout(&self, op: LayoutOp) -> Result<String, String> {
        let should_settle = op.may_dispatch_async();
        let res = self
            .ask(|reply| McpRequest::ManageLayout(op, reply))
            .unwrap_or_else(|| Err(EDITOR_GONE.into()))?;
        if should_settle {
            let _ = self.settle();
            return self.workspace_layout();
        }
        Ok(res)
    }

    fn manage_buffer(&self, op: BufferOp) -> Result<String, String> {
        let should_settle = op.may_dispatch_async();
        let res = self
            .ask(|reply| McpRequest::ManageBuffer(op, reply))
            .unwrap_or_else(|| Err(EDITOR_GONE.into()))?;
        if should_settle {
            let _ = self.settle();
            return self.workspace_layout();
        }
        Ok(res)
    }

    fn messages(&self, count: usize) -> Result<String, String> {
        self.ask(|tx| McpRequest::Messages(count, tx))
            .unwrap_or_else(|| Err(EDITOR_GONE.into()))
    }

    fn theme_palette(&self) -> Result<String, String> {
        self.ask(McpRequest::ThemePalette)
            .unwrap_or_else(|| Err(EDITOR_GONE.into()))
    }

    fn press_keys(&self, keys: &str) -> Result<String, String> {
        let strokes = parse_keys(keys)?;
        if strokes.is_empty() {
            return Err("no keys given".into());
        }
        let before = self.settle()?;
        let mut after = before.clone();
        for ks in strokes.iter().cloned() {
            self.ask(|tx| McpRequest::PressKey(ks, tx))
                .unwrap_or_else(|| Err(EDITOR_GONE.into()))?;
            after = self.settle()?;
        }
        let new = after.echo_count.saturating_sub(before.echo_count);
        let messages = if new == 0 {
            String::new()
        } else {
            self.messages(new.min(KEY_MESSAGES_CAP))?
        };
        Ok(key_report(&strokes, &before, &after, &messages))
    }

    fn log(&self, line: String) {
        let _ = self.tx.unbounded_send(McpRequest::Log(line));
    }
}

impl EditorBackend {
    /// Wait for the editor to go quiet: drain the engine (a blocking eval
    /// queues behind every command already dispatched), let the foreground
    /// apply what it produced, and repeat until nothing changes (replays and
    /// hooks chain several rounds).
    fn settle(&self) -> Result<KeyState, String> {
        let mut last: Option<KeyState> = None;
        for _ in 0..SETTLE_ROUNDS {
            let _ = self.engine.eval_sync("0");
            let state = self.ask(McpRequest::KeyState).ok_or(EDITOR_GONE)?;
            if state.pending_opens > 0 {
                std::thread::sleep(Duration::from_millis(15));
                last = Some(state);
                continue;
            }
            if last.as_ref() == Some(&state) {
                break;
            }
            last = Some(state);
        }
        last.ok_or_else(|| EDITOR_GONE.into())
    }
}

/// Parse `press_keys` notation: whitespace-separated keys, Emacs-style
/// (`C-x`, `M-f`, `s-v`, `RET`, `<left>`) or gpui-style (`ctrl-x`, `enter`),
/// plus double-quoted strings that type each character.
pub(super) fn parse_keys(seq: &str) -> Result<Vec<Keystroke>, String> {
    let mut out = Vec::new();
    let mut chars = seq.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '"' {
            chars.next();
            if chars.peek().is_none_or(|n| n.is_whitespace()) {
                out.push(char_key('"'));
                continue;
            }
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '"' => {
                        closed = true;
                        break;
                    }
                    '\\' => match chars.next() {
                        Some('n') => out.push(named_key("enter")),
                        Some('t') => out.push(named_key("tab")),
                        Some(c) => out.push(char_key(c)),
                        None => break,
                    },
                    '\n' => out.push(named_key("enter")),
                    '\t' => out.push(named_key("tab")),
                    c => out.push(char_key(c)),
                }
            }
            if !closed {
                return Err("unterminated string in keys".into());
            }
        } else {
            let mut token = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                token.push(c);
                chars.next();
            }
            out.push(parse_key(&token)?);
        }
    }
    Ok(out)
}

/// Keys with names, as gpui spells them.
const NAMED_KEYS: &[&str] = &[
    "enter",
    "escape",
    "space",
    "backspace",
    "tab",
    "delete",
    "insert",
    "left",
    "right",
    "up",
    "down",
    "home",
    "end",
    "pageup",
    "pagedown",
];

fn named_key(key: &str) -> Keystroke {
    Keystroke {
        modifiers: gpui::Modifiers::default(),
        key: key.into(),
        key_char: None,
    }
}

/// A typed character: an uppercase letter is shift + the letter, as the
/// platform reports it; the window's simulated IME fills in the text.
fn char_key(c: char) -> Keystroke {
    let mut modifiers = gpui::Modifiers::default();
    let key = match c {
        ' ' => "space".to_string(),
        c if c.is_uppercase() => {
            modifiers.shift = true;
            c.to_lowercase().collect()
        }
        c => c.to_string(),
    };
    Keystroke {
        modifiers,
        key,
        key_char: Some(c.to_string()),
    }
}

/// One key token, Emacs- or gpui-style.
fn parse_key(token: &str) -> Result<Keystroke, String> {
    let unknown = || format!("unknown key: {token}");
    let mut modifiers = gpui::Modifiers::default();
    let mut rest = token;
    // Emacs modifier prefixes. `C--` is C- then the `-` key.
    loop {
        let flag = match rest.get(..2) {
            Some("C-") => &mut modifiers.control,
            Some("M-") => &mut modifiers.alt,
            Some("S-") => &mut modifiers.shift,
            Some("s-") => &mut modifiers.platform,
            _ => break,
        };
        if rest.len() == 2 {
            break;
        }
        *flag = true;
        rest = &rest[2..];
    }
    let emacs_name = match rest {
        "RET" => Some("enter"),
        "SPC" => Some("space"),
        "TAB" => Some("tab"),
        "ESC" => Some("escape"),
        "DEL" => Some("backspace"),
        _ => None,
    };
    let key = if let Some(name) = emacs_name {
        name.to_string()
    } else if let Some(inner) = rest.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        let inner = inner.to_ascii_lowercase();
        match inner.as_str() {
            "return" => "enter".into(),
            "esc" => "escape".into(),
            "del" => "delete".into(),
            "prior" => "pageup".into(),
            "next" => "pagedown".into(),
            k if NAMED_KEYS.contains(&k) || is_function_key(k) => inner.clone(),
            _ => return Err(unknown()),
        }
    } else if rest.chars().count() == 1 {
        let c = rest.chars().next().ok_or_else(unknown)?;
        let mut ks = char_key(c);
        ks.modifiers.control |= modifiers.control;
        ks.modifiers.alt |= modifiers.alt;
        ks.modifiers.platform |= modifiers.platform;
        ks.modifiers.shift |= modifiers.shift;
        // A chord's text is the platform's business; a plain key types itself.
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            ks.key_char = None;
        }
        return Ok(ks);
    } else if NAMED_KEYS.contains(&rest) || is_function_key(rest) {
        rest.to_string()
    } else if rest.contains('-') && rest.len() > 1 && modifiers == gpui::Modifiers::default() {
        // gpui-style: `ctrl-x`, `alt-shift-f`, `cmd-v`.
        let ks = Keystroke::parse(rest).map_err(|_| unknown())?;
        let named = NAMED_KEYS.contains(&ks.key.as_str()) || is_function_key(&ks.key);
        if ks.key.chars().count() != 1 && !named {
            return Err(unknown());
        }
        return Ok(ks);
    } else {
        return Err(unknown());
    };
    Ok(Keystroke {
        modifiers,
        key,
        key_char: None,
    })
}

fn is_function_key(k: &str) -> bool {
    k.strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

/// A keystroke in Emacs notation, for the report.
fn key_name(ks: &Keystroke) -> String {
    let mut out = String::new();
    let m = &ks.modifiers;
    for (on, prefix) in [(m.control, "C-"), (m.alt, "M-"), (m.platform, "s-")] {
        if on {
            out.push_str(prefix);
        }
    }
    // A shifted character shows as itself (`A`); a shifted named key as `S-`.
    let shifted_char = m.shift && ks.key.chars().count() == 1;
    if m.shift && !shifted_char {
        out.push_str("S-");
    }
    let key = match ks.key.as_str() {
        "enter" => "RET".to_string(),
        "space" => "SPC".to_string(),
        "tab" => "TAB".to_string(),
        "escape" => "ESC".to_string(),
        "backspace" => "DEL".to_string(),
        k if k.chars().count() == 1 && shifted_char => k.to_uppercase(),
        k if k.chars().count() == 1 => k.to_string(),
        k => format!("<{k}>"),
    };
    out.push_str(&key);
    out
}

/// Concise one-line summary of an open transient popup for `press_keys`.
fn format_transient_state(tr: &TransientState) -> String {
    let mut parts = Vec::new();
    for col in &tr.columns {
        let rows: Vec<String> = col
            .rows
            .iter()
            .map(|r| format!("[{}] {}", r.key, r.label))
            .collect();
        if let Some(title) = col.title.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("{title}: {}", rows.join(", ")));
        } else {
            parts.push(rows.join(", "));
        }
    }
    let sticky = if tr.sticky { " (sticky)" } else { "" };
    if tr.title.is_empty() {
        format!("{sticky}{}", parts.join(" | "))
            .trim_start()
            .to_string()
    } else {
        format!("{}{sticky} — {}", tr.title, parts.join(" | "))
    }
}

/// What `press_keys` returns: the keys, then the state they left.
fn key_report(keys: &[Keystroke], before: &KeyState, after: &KeyState, messages: &str) -> String {
    let names: Vec<String> = keys.iter().map(key_name).collect();
    let mut out = format!("pressed: {} ({} key(s))\n", names.join(" "), keys.len());
    if after.buffer != before.buffer {
        out.push_str(&format!("buffer: {} (was {})", after.buffer, before.buffer));
    } else {
        out.push_str(&format!("buffer: {}", after.buffer));
    }
    out.push_str(&format!("  [{}]\n", after.modes));
    if after.tab_group_count > 1
        || before.tab_group_count > 1
        || after.tab_group_id != before.tab_group_id
    {
        out.push_str(&format!(
            "tab group: #{} {:?} ({} group(s))",
            after.tab_group_id, after.tab_group_label, after.tab_group_count
        ));
        if after.tab_group_id != before.tab_group_id {
            out.push_str(&format!(
                " (was #{} {:?})",
                before.tab_group_id, before.tab_group_label
            ));
        }
        out.push('\n');
    }
    if after.pane_count > 1
        || before.pane_count > 1
        || after.pane_id != before.pane_id
        || after.zoomed_pane.is_some()
        || before.zoomed_pane.is_some()
    {
        out.push_str(&format!(
            "pane: {} ({} pane(s))",
            after.pane_id, after.pane_count
        ));
        if after.pane_id != before.pane_id {
            out.push_str(&format!(" (was pane {})", before.pane_id));
        }
        if let Some(z) = after.zoomed_pane {
            out.push_str(&format!(", zoomed: pane {z}"));
        }
        out.push('\n');
    }
    out.push_str(&format!("state: {}\n", after.state));
    out.push_str(&format!(
        "point: byte {} (line {}, column {}, 0-based)\n",
        after.point, after.line, after.column
    ));
    out.push_str(&format!("line: {:?}\n", after.current_line));
    let changed = after.buffer == before.buffer && after.text_hash != before.text_hash;
    out.push_str(&format!(
        "text changed: {}\n",
        if after.buffer != before.buffer {
            "(different buffer)"
        } else if changed {
            "yes"
        } else {
            "no"
        }
    ));
    if !after.pending.is_empty() {
        out.push_str(&format!("pending prefix: {}\n", after.pending));
    }
    if let Some(mb) = &after.minibuffer {
        out.push_str(&format!("minibuffer: {mb}\n"));
    }
    if let Some(helm) = &after.helm {
        out.push_str(&format!("helm: {helm}\n"));
    }
    if let Some(tr) = &after.transient {
        out.push_str(&format!("transient: {tr}\n"));
    }
    if !after.echo_area.is_empty() {
        out.push_str(&format!("echo area: {}\n", after.echo_area));
    }
    if !messages.is_empty() {
        out.push_str("messages:\n");
        for line in messages.lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// Dispatch one keystroke through the editor's window — gpui's own path for a
/// real key press: the window's action keymap (RET, DEL, arrows, …), then the
/// focused element's key-down listeners (the editor's modal layers), then,
/// if no one stopped it, the text-input handler.
fn press_key(this: &WeakEntity<Editor>, ks: Keystroke, cx: &mut AsyncApp) -> Result<(), String> {
    let window = this
        .read_with(cx, |e, _| e.window_handle)
        .map_err(|_| EDITOR_GONE.to_string())?
        .ok_or("the editor has not been drawn in a window yet")?;
    cx.update_window(window, |_, window, cx| {
        window.dispatch_keystroke(ks, cx);
    })
    .map_err(|_| "the editor's window is closed".to_string())
}

/// Cap on the `*mcp-server*` request log.
pub(super) const MCP_LOG_CAP: usize = 200;

impl Editor {
    /// Listening endpoint URL when this editor's local MCP server is active.
    pub(crate) fn mcp_server_listening_url(&self) -> Option<String> {
        self.mcp
            .as_ref()
            .map(|m| crate::mcp::endpoint_url(m.server.port))
    }
    /// Apply any deferred `reconcile_mcp_server` queued during a Scheme command
    /// batch (e.g. `init.scm` setting `mcp-server`, `mcp-server-port`, and
    /// `mcp-server-token` in sequence).
    pub(super) fn flush_mcp_reconcile(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.mcp_reconcile_pending) {
            self.reconcile_mcp_server(cx);
        }
    }

    /// Run `f` while deferring `reconcile_mcp_server` until the outermost
    /// batch finishes, so multiple `mcp-server*` options start the server once.
    pub(super) fn with_deferred_mcp_reconcile(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let prev = std::mem::replace(&mut self.mcp_reconcile_deferred, true);
        f(self, cx);
        self.mcp_reconcile_deferred = prev;
        if !prev {
            self.flush_mcp_reconcile(cx);
        }
    }

    /// Start, stop, or restart the MCP server to match the `mcp-server`,
    /// `mcp-server-port`, and `mcp-server-token` options. Idempotent.
    pub(super) fn reconcile_mcp_server(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<crate::settings::Settings>();
        let (enabled, port) = (settings.mcp_server(), settings.mcp_server_port());
        let configured_token = settings.mcp_server_token().map(str::to_string);
        if !enabled {
            if self.mcp.take().is_some() {
                self.mcp_log_line("server stopped".into());
                self.echo("MCP server stopped", cx);
            }
            return;
        }
        let token = match configured_token.map_or_else(crate::mcp::load_or_create_token, Ok) {
            Ok(token) => token,
            Err(e) => {
                self.echo(format!("MCP server not started: {e}"), cx);
                return;
            }
        };
        if self
            .mcp
            .as_ref()
            .is_some_and(|m| m.server.port == port && m.token == token)
        {
            return;
        }
        // Restarting: stop the old server first so its port is free. Only
        // then is a brief AddrInUse expected (our listener closing).
        let restarting = self.mcp.take().is_some_and(|m| m.server.port == port);
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let backend = Arc::new(EditorBackend {
            engine: self.script.action_handle(),
            tx,
        });
        match McpServer::start(port, token.clone(), backend, restarting) {
            Ok(server) => {
                let drain = cx.spawn(async move |this, cx| {
                    while let Some(request) = rx.next().await {
                        // A keystroke goes through the window, which updates
                        // the editor itself — so not from inside an update.
                        let request = match request {
                            McpRequest::PressKey(ks, reply) => {
                                let _ = reply.send(press_key(&this, ks, cx));
                                continue;
                            }
                            other => other,
                        };
                        if this
                            .update(cx, |editor, cx| editor.on_mcp_request(request, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                let url = format!("http://127.0.0.1:{}/mcp", server.port);
                self.mcp_log_line(format!("listening on {url}"));
                self.mcp = Some(McpState {
                    server,
                    token,
                    _drain: drain,
                });
                self.echo(format!("MCP server on {url} — M-x mcp-server-info"), cx);
            }
            Err(e) => self.echo(
                format!("MCP server could not listen on port {port}: {e}"),
                cx,
            ),
        }
    }

    fn mcp_log_line(&mut self, line: String) {
        let stamped = format!("{} {line}", jiff::ZonedDateTime::now().strftime("%H:%M:%S"));
        self.mcp_log.push(stamped.clone());
        self.append_to_log_buffer("*mcp-server*", &stamped);
    }

    fn on_mcp_request(&mut self, request: McpRequest, cx: &mut Context<Self>) {
        match request {
            McpRequest::PublishPoint(reply) => {
                self.publish_point();
                let _ = reply.send(());
            }
            McpRequest::Apply(commands, reply) => {
                // Capture what the batch echoes: swap the message log out,
                // apply, and splice the new tail back in.
                let before = self.messages.take();
                self.apply_script_outcome(
                    ScriptOutcome::Commands {
                        commands,
                        message: None,
                    },
                    cx,
                );
                let new = std::mem::replace(&mut self.messages, before);
                for m in new.iter() {
                    self.messages.push(m.clone());
                }
                let _ = reply.send(new.to_vec());
            }
            McpRequest::BufferText {
                name,
                terminal_id,
                lines,
                tail_lines,
                faces,
                reply,
            } => {
                let theme = cx.global::<crate::theme::Theme>();
                let resolved_name = match terminal_id {
                    Some(tid) => match self.terminals.get(&tid) {
                        Some(t) => Some(t.buffer_name.clone()),
                        None => {
                            let _ = reply.send(Err(format!("no terminal #{tid}")));
                            return;
                        }
                    },
                    None => name,
                };
                let _ = reply.send(self.mcp_buffer_text_with_theme(
                    resolved_name.as_deref(),
                    lines,
                    tail_lines,
                    faces,
                    Some(theme),
                ));
            }
            McpRequest::ListBuffers { grouped, reply } => {
                let _ = reply.send(self.mcp_list_buffers(grouped));
            }
            McpRequest::WorkspaceLayout(reply) => {
                let _ = reply.send(self.mcp_workspace_layout());
            }
            McpRequest::ManageLayout(op, reply) => {
                let _ = reply.send(self.mcp_manage_layout(op, cx));
            }
            McpRequest::ManageBuffer(op, reply) => {
                let _ = reply.send(self.mcp_manage_buffer(op, cx));
            }
            McpRequest::Messages(count, reply) => {
                let text = self.messages.join_newest(count, "\n");
                let _ = reply.send(Ok(if text.is_empty() {
                    "(no messages)".into()
                } else {
                    text
                }));
            }
            McpRequest::ThemePalette(reply) => {
                let _ = reply.send(Ok(cx.global::<crate::theme::Theme>().format_palette()));
            }
            McpRequest::KeyState(reply) => {
                let _ = reply.send(self.key_state());
            }
            // The drain loop dispatches these itself, outside any update.
            McpRequest::PressKey(_, reply) => {
                let _ = reply.send(Err("internal: keystroke not sent to the window".into()));
            }
            McpRequest::Log(line) => self.mcp_log_line(line),
        }
    }

    /// The state `press_keys` reports (see [`KeyState`]).
    pub(super) fn key_state(&self) -> KeyState {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let (point, line, column, current_line) = if let Some(hex) = &self.active.hex {
            hex.data.bytes().hash(&mut hasher);
            let offset = hex.view.cursor;
            let row_w = hex.view.row_width().max(1);
            (
                offset,
                offset / row_w,
                offset % row_w,
                format!("offset 0x{offset:08x} ({} byte(s))", hex.data.len()),
            )
        } else if let Some(grid) = &self.active.grid {
            grid.xlsx.sheet.hash(&mut hasher);
            let (rows, cols) = grid.used();
            (rows, cols).hash(&mut hasher);
            for r in 0..rows {
                for c in 0..cols {
                    grid.cell(r, c).hash(&mut hasher);
                }
            }
            if let Some(edit) = &grid.view.edit {
                edit.text.hash(&mut hasher);
            }
            let (r, c) = grid.view.cursor;
            (r, r, c, grid.displayed_cell(r, c).into_owned())
        } else {
            let buffer = &self.active.buffer;
            let point = self.point();
            let (line, column) = buffer.byte_to_position(point);
            let text = buffer.full_text();
            text.hash(&mut hasher);
            let current_line = text
                .get(buffer.line_range(line.min(buffer.line_count().saturating_sub(1))))
                .unwrap_or("")
                .trim_end_matches('\n')
                .to_string();
            (point, line, column, current_line)
        };
        let state = match self.evil {
            EvilState::Disabled => "emacs",
            EvilState::Normal => "normal",
            EvilState::Insert => "insert",
            EvilState::Visual => "visual",
            EvilState::VisualLine => "visual-line",
            EvilState::VisualBlock => "visual-block",
        };
        let state = match (self.evil, self.modal_helix) {
            (EvilState::Disabled, _) => state.to_string(),
            (_, true) => format!("helix {state}"),
            (_, false) => format!("evil {state}"),
        };
        let active_group_id = self
            .workspace_tabs
            .get(self.active_workspace_idx)
            .map_or(1, |w| w.id);
        let tab_group_label = self
            .tab_group_snapshots()
            .into_iter()
            .find(|g| g.id == active_group_id)
            .map(|g| g.label)
            .unwrap_or_else(|| super::titlebar_menu::local_computer_label().to_string());
        KeyState {
            buffer: self.active.name.to_string(),
            modes: self.active.modes.names().join(" "),
            state,
            point,
            line,
            column,
            current_line,
            text_hash: hasher.finish(),
            pending: self.pending_keys.join(" "),
            minibuffer: self.minibuffer.as_ref().map(|m| {
                if m.secret.is_some() {
                    format!("{}(secret input hidden)", m.prompt)
                } else {
                    format!("{}{}", m.prompt, m.input)
                }
            }),
            helm: self.helm.as_ref().map(|h| h.prompt_and_pattern()),
            transient: self.transient.as_ref().map(format_transient_state),
            echo_area: self.status.to_string(),
            echo_count: self.echo_count,
            tab_group_id: active_group_id,
            tab_group_label,
            tab_group_count: self.workspace_tabs.len().max(1),
            pane_id: self.selected_pane,
            pane_count: self.layout.leaves().len().max(1),
            zoomed_pane: self.zoomed_pane(),
            pending_opens: self.pending_opens.len(),
        }
    }

    /// Cell dimensions suffix (`  80x24`) for a pane when bounds and font
    /// metrics are known, so dashboard/plot callers can size charts accurately.
    fn mcp_pane_cells_suffix(&self, pane_id: usize) -> String {
        let cw = f32::from(self.char_width);
        let lh = f32::from(self.line_height);
        if cw <= 0.0 || lh <= 0.0 {
            return String::new();
        }
        let Some((_, bounds)) = self.pane_bounds.iter().find(|(id, _)| *id == pane_id) else {
            return String::new();
        };
        let cols = (f32::from(bounds.size.width) / cw).floor().max(0.0) as usize;
        let rows = (f32::from(bounds.size.height) / lh).floor().max(0.0) as usize;
        if cols == 0 || rows == 0 {
            return String::new();
        }
        format!("  {cols}x{rows}")
    }

    /// Extra terminal metadata suffix (`  term_id: ...`, `  cwd: ...`, `  title: ...`,
    /// `  [exited]`) for MCP pane and buffer listings.
    fn mcp_terminal_suffix(&self, doc: &Document) -> String {
        let Some((&term_id, term)) = self
            .terminals
            .iter()
            .find(|(_, t)| t.buffer_name == doc.name)
        else {
            return String::new();
        };
        let mut out = format!("  term_id: {term_id}");
        if let Some(cwd) = term.cwd.as_deref() {
            out.push_str(&format!("  cwd: {}", cwd.display()));
        }
        if !term.title.is_empty() && term.title != doc.name {
            out.push_str(&format!("  title: {:?}", term.title));
        }
        if term.exited {
            out.push_str("  [exited]");
        }
        out
    }

    /// Locate the `(tab_group_id, pane_id)` currently displaying terminal
    /// `terminal_id`, searching the active tab group first and then every
    /// inactive workspace tab group (preferring each group's selected pane).
    /// Returns `Err` if `terminal_id` does not exist, or `Ok(None)` if its
    /// buffer is currently unattached.
    fn find_terminal_pane(&self, terminal_id: u64) -> Result<Option<(u64, usize)>, String> {
        let Some(term) = self.terminals.get(&terminal_id) else {
            return Err(format!("no terminal with id {terminal_id}"));
        };
        let buf = term.buffer_name.as_str();
        if let Some(active_id) = self.active_tab_group_id() {
            if self.active.name == buf {
                return Ok(Some((active_id, self.selected_pane)));
            }
            if let Some(pane) = self
                .panes
                .iter()
                .find(|p| p.buffer == buf && self.layout.contains(p.id))
            {
                return Ok(Some((active_id, pane.id)));
            }
        }
        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            if ws_idx == self.active_workspace_idx {
                continue;
            }
            if ws
                .panes
                .iter()
                .any(|p| p.id == ws.selected_pane && p.buffer == buf && ws.layout.contains(p.id))
            {
                return Ok(Some((ws.id, ws.selected_pane)));
            }
            if let Some(pane) = ws
                .panes
                .iter()
                .find(|p| p.buffer == buf && ws.layout.contains(p.id))
            {
                return Ok(Some((ws.id, pane.id)));
            }
        }
        Ok(None)
    }

    /// Resolve a [`TabGroupTarget`] into `(target_tab_group_id, default_pane_id)`.
    ///
    /// When `terminal_id` is set, resolves live to whichever tab group and pane
    /// currently display that terminal (even if it moved since launch). If the
    /// terminal buffer is currently unattached, falls back to `tab_group_id`
    /// when supplied.
    fn resolve_tab_group_target(
        &self,
        target: TabGroupTarget,
    ) -> Result<(Option<u64>, Option<usize>), String> {
        if let Some(tid) = target.terminal_id {
            if let Some((ws_id, pane_id)) = self.find_terminal_pane(tid)? {
                return Ok((Some(ws_id), Some(pane_id)));
            }
            if let Some(ws_id) = target.tab_group_id {
                if !self.workspace_tabs.iter().any(|w| w.id == ws_id) {
                    return Err(format!("no tab group #{ws_id}"));
                }
                return Ok((Some(ws_id), None));
            }
            let name = self
                .terminals
                .get(&tid)
                .map(|t| t.buffer_name.as_str())
                .unwrap_or("");
            return Err(format!(
                "terminal {tid} ({name:?}) is not displayed in any tab group"
            ));
        }
        if let Some(ws_id) = target.tab_group_id {
            if !self.workspace_tabs.iter().any(|w| w.id == ws_id) {
                return Err(format!("no tab group #{ws_id}"));
            }
            return Ok((Some(ws_id), None));
        }
        Ok((None, None))
    }

    /// Pick a fresh untitled buffer name (`[No Name]`, `[No Name]<2>`, …).
    fn mcp_next_untitled_name(&self) -> String {
        let mut n = 1;
        loop {
            let candidate = if n == 1 {
                "[No Name]".to_string()
            } else {
                format!("[No Name]<{n}>")
            };
            if !self.has_buffer(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    /// Status flag suffix for MCP buffer/pane listings (`(modified, zoomed, ...)`).
    fn mcp_doc_flags(&self, doc: &Document, is_zoomed: bool) -> String {
        let mut flags = Vec::new();
        if doc.modified {
            flags.push("modified");
        }
        if is_zoomed {
            flags.push("zoomed");
        }
        if doc.has_unread_completion {
            flags.push("unread");
        }
        if self.doc_is_running(doc) {
            flags.push("running");
        }
        if flags.is_empty() {
            String::new()
        } else {
            format!("  ({})", flags.join(", "))
        }
    }

    /// `list_buffers`: flat list of open buffers, or grouped by workspace tab group.
    pub(super) fn mcp_list_buffers(&self, grouped: bool) -> Result<String, String> {
        if !grouped {
            let mut out = Vec::new();
            for (doc, current) in std::iter::once((&self.active, true))
                .chain(self.inactive.iter().map(|d| (d, false)))
            {
                out.push(format!(
                    "{} {}  [{}]{}",
                    if current { "*" } else { " " },
                    doc.name,
                    doc.modes.names().join(" "),
                    doc.path
                        .as_deref()
                        .map(|p| format!("  {}", p.display()))
                        .unwrap_or_default(),
                ));
            }
            return Ok(out.join("\n"));
        }

        let labels: HashMap<u64, String> = self
            .tab_group_snapshots()
            .into_iter()
            .map(|g| (g.id, g.label))
            .collect();
        let mut attached = HashSet::new();
        let mut out = Vec::new();

        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            let is_active_ws = ws_idx == self.active_workspace_idx;
            let label = labels
                .get(&ws.id)
                .map(String::as_str)
                .unwrap_or(super::titlebar_menu::local_computer_label());
            let (panes, layout, selected_pane, zoomed) = if is_active_ws {
                (
                    &self.panes,
                    &self.layout,
                    self.selected_pane,
                    self.zoomed_pane(),
                )
            } else {
                (
                    &ws.panes,
                    &ws.layout,
                    ws.selected_pane,
                    ws.zoomed_pane
                        .filter(|id| ws.layout.leaves().len() > 1 && ws.layout.contains(*id)),
                )
            };
            let zoom_note = zoomed.map_or(String::new(), |z| format!("  (zoomed: pane {z})"));
            out.push(format!(
                "{} tab group #{} {:?}{zoom_note}",
                if is_active_ws { "*" } else { " " },
                ws.id,
                label
            ));

            let mut seen_in_group = HashSet::new();
            for pane_id in layout.leaves() {
                let buf_name = if is_active_ws && pane_id == selected_pane {
                    self.active.name.as_str()
                } else if let Some(p) = panes.iter().find(|p| p.id == pane_id) {
                    p.buffer.as_str()
                } else {
                    continue;
                };
                if !seen_in_group.insert(buf_name.to_string()) {
                    continue;
                }
                attached.insert(buf_name.to_string());
                let is_current = is_active_ws && buf_name == self.active.name;
                if let Some(doc) = self.doc_by_name(buf_name) {
                    let is_zoomed = zoomed == Some(pane_id);
                    out.push(format!(
                        "  {} {}  [{}]{}{}{}",
                        if is_current { "*" } else { " " },
                        doc.name,
                        doc.modes.names().join(" "),
                        doc.path
                            .as_deref()
                            .map(|p| format!("  {}", p.display()))
                            .unwrap_or_default(),
                        self.mcp_doc_flags(doc, is_zoomed),
                        self.mcp_terminal_suffix(doc),
                    ));
                }
            }
        }

        let unattached: Vec<&Document> = self
            .docs()
            .filter(|d| !attached.contains(&d.name))
            .collect();
        if !unattached.is_empty() {
            out.push("other buffers:".into());
            for doc in unattached {
                let is_current = doc.name == self.active.name;
                out.push(format!(
                    "  {} {}  [{}]{}{}{}",
                    if is_current { "*" } else { " " },
                    doc.name,
                    doc.modes.names().join(" "),
                    doc.path
                        .as_deref()
                        .map(|p| format!("  {}", p.display()))
                        .unwrap_or_default(),
                    self.mcp_doc_flags(doc, false),
                    self.mcp_terminal_suffix(doc),
                ));
            }
        }
        Ok(out.join("\n"))
    }

    /// `workspace_layout`: synchronous snapshot of all workspace tab groups,
    /// split trees, panes, zoom state, and unattached buffers.
    pub(super) fn mcp_workspace_layout(&self) -> Result<String, String> {
        let labels: HashMap<u64, String> = self
            .tab_group_snapshots()
            .into_iter()
            .map(|g| (g.id, g.label))
            .collect();
        let active_ws = self.workspace_tabs.get(self.active_workspace_idx);
        let active_id = active_ws.map_or(1, |w| w.id);
        let active_label = labels
            .get(&active_id)
            .map(String::as_str)
            .unwrap_or(super::titlebar_menu::local_computer_label());

        let mut out = vec![format!(
            "tab groups: {}  (active: #{active_id} {active_label:?})",
            self.workspace_tabs.len()
        )];
        let mut attached = HashSet::new();

        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            let is_active_ws = ws_idx == self.active_workspace_idx;
            let label = labels
                .get(&ws.id)
                .map(String::as_str)
                .unwrap_or(super::titlebar_menu::local_computer_label());
            let (panes, layout, selected_pane, zoomed) = if is_active_ws {
                (
                    &self.panes,
                    &self.layout,
                    self.selected_pane,
                    self.zoomed_pane(),
                )
            } else {
                (
                    &ws.panes,
                    &ws.layout,
                    ws.selected_pane,
                    ws.zoomed_pane
                        .filter(|id| ws.layout.leaves().len() > 1 && ws.layout.contains(*id)),
                )
            };

            out.push(String::new());
            let zoom_note = zoomed.map_or(String::new(), |z| format!("  (zoomed: pane {z})"));
            out.push(format!(
                "{} tab group #{} {:?}{zoom_note}",
                if is_active_ws { "*" } else { " " },
                ws.id,
                label
            ));
            out.push(format!("  layout: {}", format_window_layout(layout)));
            out.push("  panes:".into());
            for pane_id in layout.leaves() {
                let buf_name = if is_active_ws && pane_id == selected_pane {
                    self.active.name.as_str()
                } else if let Some(p) = panes.iter().find(|p| p.id == pane_id) {
                    p.buffer.as_str()
                } else {
                    continue;
                };
                attached.insert(buf_name.to_string());
                let is_selected = pane_id == selected_pane;
                let is_zoomed = zoomed == Some(pane_id);
                let marker = if is_selected { "*" } else { " " };
                let size_suffix = if is_active_ws {
                    self.mcp_pane_cells_suffix(pane_id)
                } else {
                    String::new()
                };
                if let Some(doc) = self.doc_by_name(buf_name) {
                    out.push(format!(
                        "    {marker} pane {pane_id}: {}  [{}]{}{}{}{}",
                        doc.name,
                        doc.modes.names().join(" "),
                        doc.path
                            .as_deref()
                            .map(|p| format!("  {}", p.display()))
                            .unwrap_or_default(),
                        self.mcp_doc_flags(doc, is_zoomed),
                        size_suffix,
                        self.mcp_terminal_suffix(doc),
                    ));
                } else {
                    out.push(format!(
                        "    {marker} pane {pane_id}: {buf_name}{size_suffix}"
                    ));
                }
            }
        }

        let unattached: Vec<&Document> = self
            .docs()
            .filter(|d| !attached.contains(&d.name))
            .collect();
        if !unattached.is_empty() {
            out.push(String::new());
            out.push("unattached buffers:".into());
            for doc in unattached {
                out.push(format!(
                    "  {}  [{}]{}{}{}",
                    doc.name,
                    doc.modes.names().join(" "),
                    doc.path
                        .as_deref()
                        .map(|p| format!("  {}", p.display()))
                        .unwrap_or_default(),
                    self.mcp_doc_flags(doc, false),
                    self.mcp_terminal_suffix(doc),
                ));
            }
        }
        Ok(out.join("\n"))
    }

    /// `manage_layout`: apply a structured pane or tab-group action and return
    /// the updated workspace layout snapshot.
    pub(super) fn mcp_manage_layout(
        &mut self,
        op: LayoutOp,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let ensure_pane = |ed: &Self, id: usize, explicit_ws: Option<u64>| -> Result<(), String> {
            if ed.layout.contains(id) && ed.pane(id).is_some() {
                Ok(())
            } else if let Some(ws_id) = explicit_ws {
                Err(format!("no pane {id} in tab group #{ws_id}"))
            } else {
                Err(format!("no pane {id} in active tab group"))
            }
        };
        let is_split_right = matches!(op, LayoutOp::SplitRight { .. });
        match op {
            LayoutOp::SplitRight {
                pane_id,
                ratio,
                buffer,
                new_buffer,
                file,
                terminal,
                target,
            }
            | LayoutOp::SplitBelow {
                pane_id,
                ratio,
                buffer,
                new_buffer,
                file,
                terminal,
                target,
            } => {
                let axis = if is_split_right {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                };
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                let is_background = target_ws.is_some() && target_ws != self.active_tab_group_id();
                let effective_pane = pane_id.or(default_pane);
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    ed.mcp_split_pane(
                        axis,
                        effective_pane,
                        ratio,
                        buffer,
                        new_buffer,
                        file,
                        terminal,
                        is_background,
                        target_ws,
                        cx,
                    )
                })?;
            }
            LayoutOp::ClosePane { pane_id, target } => {
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                let effective_pane = pane_id.or(default_pane);
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    let pane = effective_pane.unwrap_or(ed.selected_pane);
                    ensure_pane(ed, pane, target_ws)?;
                    if ed.layout.leaves().len() < 2 {
                        return Err("cannot close the only pane in this tab group".into());
                    }
                    ed.close_pane_if_not_sole(pane, cx);
                    Ok(())
                })?;
            }
            LayoutOp::CloseOtherPanes { target } => {
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    if let Some(id) = default_pane {
                        ensure_pane(ed, id, target_ws)?;
                        ed.select_pane(id, cx);
                    }
                    ed.delete_other_windows(cx);
                    Ok(())
                })?;
            }
            LayoutOp::FocusPane {
                pane_id,
                direction,
                target,
            } => {
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    if let Some(id) = pane_id {
                        ensure_pane(ed, id, target_ws)?;
                        ed.select_pane(id, cx);
                    } else if let Some(dir) = direction {
                        if let Some(anchor) = default_pane {
                            ensure_pane(ed, anchor, target_ws)?;
                            ed.select_pane(anchor, cx);
                        }
                        match dir.trim().to_ascii_lowercase().as_str() {
                            "left" => ed.window_move(Dir::Left, cx),
                            "right" => ed.window_move(Dir::Right, cx),
                            "up" => ed.window_move(Dir::Up, cx),
                            "down" => ed.window_move(Dir::Down, cx),
                            "next" => ed.other_window(cx),
                            "previous" | "prev" => ed.previous_window(cx),
                            other => {
                                return Err(format!(
                                    "invalid focus direction {other:?} (expected left, right, up, down, next, or previous)"
                                ));
                            }
                        }
                    } else if let Some(id) = default_pane {
                        ensure_pane(ed, id, target_ws)?;
                        ed.select_pane(id, cx);
                    } else {
                        return Err(
                            "focus_pane requires `pane_id`, `direction`, or `terminal_id`".into(),
                        );
                    }
                    Ok(())
                })?;
            }
            LayoutOp::ToggleZoom { pane_id, target } => {
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                let effective_pane = pane_id.or(default_pane);
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    let pane = effective_pane.unwrap_or(ed.selected_pane);
                    ensure_pane(ed, pane, target_ws)?;
                    if ed.zoomed_pane() != Some(pane) && ed.layout.leaves().len() < 2 {
                        return Err("cannot zoom the only pane in this tab group".into());
                    }
                    ed.pane_header_toggle_zoom(pane, cx);
                    Ok(())
                })?;
            }
            LayoutOp::MovePane {
                pane_id,
                target_pane_id,
                side,
                target,
            } => {
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                let effective_pane = pane_id.or(default_pane);
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    let source = effective_pane.unwrap_or(ed.selected_pane);
                    ensure_pane(ed, source, target_ws)?;
                    ensure_pane(ed, target_pane_id, target_ws)?;
                    if source == target_pane_id {
                        return Err("cannot move a pane onto itself".into());
                    }
                    let Some(zone) = DropZone::parse(&side) else {
                        return Err(format!(
                            "invalid side {side:?} (expected left, right, top, or bottom)"
                        ));
                    };
                    ed.move_pane_to_split(source, target_pane_id, zone, cx);
                    Ok(())
                })?;
            }
            LayoutOp::Balance { target } => {
                let (target_ws, _) = self.resolve_tab_group_target(target)?;
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    ed.balance_windows(cx);
                    Ok(())
                })?;
            }
            LayoutOp::NewTabGroup => {
                self.new_workspace_tab(cx);
            }
            LayoutOp::SwitchTabGroup {
                tab_group_id,
                terminal_id,
                direction,
                pane_id,
                buffer,
            } => {
                if let Some(buf) = buffer.as_deref()
                    && self.doc_by_name(buf).is_none()
                {
                    return Err(format!("no buffer named {buf:?}"));
                }
                let (resolved_ws, default_pane) = if terminal_id.is_some() {
                    self.resolve_tab_group_target(TabGroupTarget {
                        tab_group_id,
                        terminal_id,
                    })?
                } else {
                    (tab_group_id, None)
                };
                let effective_pane = if buffer.is_none() {
                    pane_id.or(default_pane)
                } else {
                    pane_id
                };
                if let Some(id) = resolved_ws {
                    let Some(ws_idx) = self.workspace_tabs.iter().position(|w| w.id == id) else {
                        return Err(format!("no tab group #{id}"));
                    };
                    if let Some(pid) = effective_pane {
                        let has_pane = if ws_idx == self.active_workspace_idx {
                            self.layout.contains(pid) && self.pane(pid).is_some()
                        } else {
                            let ws = &self.workspace_tabs[ws_idx];
                            ws.layout.contains(pid) && ws.panes.iter().any(|p| p.id == pid)
                        };
                        if !has_pane {
                            return Err(format!("no pane {pid} in tab group #{id}"));
                        }
                        self.activate_workspace_pane(id, pid, cx);
                    } else if let Some(buf) = buffer.as_deref() {
                        self.switch_to_buffer_in_tab_group(id, buf, cx);
                    } else {
                        self.switch_workspace_tab(id, cx);
                    }
                } else if let Some(dir) = direction {
                    match dir.trim().to_ascii_lowercase().as_str() {
                        "next" => self.next_workspace_tab(cx),
                        "previous" | "prev" => self.previous_workspace_tab(cx),
                        other => {
                            return Err(format!(
                                "invalid tab group direction {other:?} (expected next or previous)"
                            ));
                        }
                    }
                    if let Some(pid) = pane_id {
                        ensure_pane(self, pid, None)?;
                        self.select_pane(pid, cx);
                    } else if let Some(buf) = buffer.as_deref() {
                        let active_id = self
                            .workspace_tabs
                            .get(self.active_workspace_idx)
                            .map_or(1, |w| w.id);
                        self.switch_to_buffer_in_tab_group(active_id, buf, cx);
                    }
                } else {
                    return Err(
                        "switch_tab_group requires `tab_group_id`, `terminal_id`, or `direction`"
                            .into(),
                    );
                }
            }
            LayoutOp::CloseTabGroup { tab_group_id } => {
                if self.workspace_tabs.len() <= 1 {
                    return Err("cannot close the only tab group".into());
                }
                if let Some(id) = tab_group_id {
                    if !self.workspace_tabs.iter().any(|w| w.id == id) {
                        return Err(format!("no tab group #{id}"));
                    }
                    self.close_workspace_tab(id, cx);
                } else {
                    self.close_active_workspace_tab(cx);
                }
            }
        }
        self.publish_point();
        self.mcp_workspace_layout()
    }

    #[allow(clippy::too_many_arguments)]
    fn mcp_split_pane(
        &mut self,
        axis: SplitAxis,
        pane_id: Option<usize>,
        ratio: Option<f32>,
        buffer: Option<String>,
        new_buffer: bool,
        file: Option<String>,
        terminal: bool,
        is_background: bool,
        explicit_ws: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(id) = pane_id {
            if !self.layout.contains(id) || self.pane(id).is_none() {
                if let Some(ws_id) = explicit_ws {
                    return Err(format!("no pane {id} in tab group #{ws_id}"));
                }
                return Err(format!("no pane {id} in active tab group"));
            }
            self.select_pane(id, cx);
        }
        if new_buffer {
            if let Some(ref name) = buffer {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err("empty buffer name".into());
                }
                if self.has_buffer(trimmed) {
                    return Err(format!("buffer named {trimmed:?} already exists"));
                }
            }
        } else if let Some(buf) = buffer.as_deref()
            && self.doc_by_name(buf).is_none()
        {
            return Err(format!("no buffer named {buf:?}"));
        }
        if let Some(ref path) = file
            && path.trim().is_empty()
        {
            return Err("empty file path".into());
        }
        let ratio = ratio.unwrap_or(0.5);
        if terminal {
            if is_background {
                let new_id = self.next_pane_id;
                self.split_window_ratio(axis, ratio, cx);
                self.mark_pane_ephemeral(new_id);
                self.select_pane(new_id, cx);
                let id = self.script.next_async_id();
                self.make_terminal(
                    crate::script::MakeTerminalArgs {
                        id,
                        name: String::new(),
                        program: String::new(),
                        args: Vec::new(),
                        directory: String::new(),
                        env: crate::process::EnvOverrides::default(),
                    },
                    cx,
                );
            } else {
                self.split_window_with_terminal_ratio(axis, ratio, cx);
            }
            return Ok(());
        }
        let new_id = self.next_pane_id;
        self.split_window_ratio(axis, ratio, cx);
        if new_buffer {
            let name = buffer
                .map(|n| n.trim().to_string())
                .unwrap_or_else(|| self.mcp_next_untitled_name());
            self.mark_pane_ephemeral(new_id);
            self.select_pane(new_id, cx);
            self.switch_to_doc(make_document(name, None, ""));
            cx.notify();
        } else if let Some(path) = file {
            self.select_pane(new_id, cx);
            let async_target = self.active_tab_group_id().map(|ws_id| (ws_id, new_id));
            self.find_file_in_target_pane(&path, async_target, cx);
        } else if let Some(buf) = buffer {
            self.select_pane(new_id, cx);
            self.switch_to_buffer_in_current_pane(&buf, true, cx);
        }
        Ok(())
    }

    /// `manage_buffer`: create, open_file, switch, save, kill, or rename a buffer
    /// without arbitrary Scheme evaluation.
    pub(super) fn mcp_manage_buffer(
        &mut self,
        op: BufferOp,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let summary = match op {
            BufferOp::Create {
                name,
                content,
                major_mode,
                switch,
                target,
            } => {
                let buf_name = match name {
                    Some(n) => {
                        let trimmed = n.trim();
                        if trimmed.is_empty() {
                            return Err("empty buffer name".into());
                        }
                        if self.has_buffer(trimmed) {
                            return Err(format!("buffer named {trimmed:?} already exists"));
                        }
                        trimmed.to_string()
                    }
                    None => self.mcp_next_untitled_name(),
                };
                let text = content.unwrap_or_default();
                let mut doc = make_document(buf_name.clone(), None, &text);
                if switch {
                    let (target_ws, _) = self.resolve_tab_group_target(target)?;
                    self.with_target_tab_group(target_ws, cx, |ed, cx| {
                        ed.switch_to_doc(doc);
                        if let Some(mode) = major_mode {
                            ed.apply_command(EditorCommand::SetMajorMode(mode), cx);
                        }
                        cx.notify();
                        Ok(())
                    })?;
                } else {
                    if let Some(mode) = major_mode {
                        doc.modes = match self.mode_registry.get(&mode) {
                            Some(_) => self.mode_registry.build_stack_checked(&mode)?,
                            None => {
                                let lang = Highlighter::for_language(&mode).map(|_| mode.clone());
                                if mode == "fundamental" {
                                    ModeStack::fundamental()
                                } else {
                                    let mut m = Mode::new(&mode);
                                    if let Some(l) = lang {
                                        m = m.with_language(l);
                                    }
                                    ModeStack::with_major(m)
                                }
                            }
                        };
                    }
                    self.inactive.push(doc);
                    self.sync_buffers();
                    cx.notify();
                }
                format!("created buffer {buf_name:?}")
            }
            BufferOp::OpenFile {
                path,
                other_window,
                target,
            } => {
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    return Err("empty file path".into());
                }
                let (target_ws, default_pane) = self.resolve_tab_group_target(target)?;
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    if other_window {
                        if let Some(anchor) = default_pane
                            && ed.layout.contains(anchor)
                            && ed.pane(anchor).is_some()
                        {
                            ed.select_pane(anchor, cx);
                        }
                        let other = ed
                            .layout
                            .leaves()
                            .into_iter()
                            .find(|&id| id != ed.selected_pane);
                        let dest_pane = match other {
                            Some(id) => id,
                            None => {
                                const SIDEBAR_SPLIT_RATIO: f32 = 0.22;
                                let new_id = ed.next_pane_id;
                                ed.split_window_ratio(
                                    SplitAxis::Horizontal,
                                    SIDEBAR_SPLIT_RATIO,
                                    cx,
                                );
                                ed.mark_pane_ephemeral(new_id);
                                new_id
                            }
                        };
                        ed.select_pane(dest_pane, cx);
                    }
                    let async_target = ed
                        .active_tab_group_id()
                        .map(|ws_id| (ws_id, ed.selected_pane));
                    ed.find_file_in_target_pane(trimmed, async_target, cx);
                    Ok(())
                })?;
                format!("opening {trimmed:?}")
            }
            BufferOp::Switch {
                buffer,
                pane_id,
                target,
            } => {
                if self.doc_by_name(&buffer).is_none() {
                    return Err(format!("no buffer named {buffer:?}"));
                }
                let (target_ws, _) = self.resolve_tab_group_target(target)?;
                self.with_target_tab_group(target_ws, cx, |ed, cx| {
                    if let Some(id) = pane_id {
                        if !ed.layout.contains(id) || ed.pane(id).is_none() {
                            if let Some(ws_id) = target_ws {
                                return Err(format!("no pane {id} in tab group #{ws_id}"));
                            }
                            return Err(format!("no pane {id} in active tab group"));
                        }
                        ed.select_pane(id, cx);
                    }
                    ed.switch_to_buffer_in_current_pane(&buffer, true, cx);
                    Ok(())
                })?;
                format!("switched to buffer {buffer:?}")
            }
            BufferOp::Save { buffer } => {
                let target = buffer.unwrap_or_else(|| self.active.name.clone());
                if target == self.active.name {
                    if self.active.remote.is_some() {
                        self.save_buffer(cx);
                        return Ok(format!("saved buffer {target:?}"));
                    }
                    let Some(path) = self.active.path.clone() else {
                        return Err(format!("buffer {target:?} is not visiting a file"));
                    };
                    if crate::save::changed_on_disk(&path) {
                        return Err(format!(
                            "buffer {target:?} changed on disk since it was read"
                        ));
                    }
                    self.run_hook_blocking("before-save-hook", cx);
                    self.grid_commit_pending(cx);
                    let bytes = self
                        .active
                        .save_bytes()
                        .map_err(|e| format!("failed to prepare {target:?}: {e}"))?;
                    crate::save::write_now(&path, &bytes)
                        .map_err(|e| format!("save failed for {target:?}: {e}"))?;
                    self.active.mark_saved();
                    let uri = document_uri(&self.active);
                    let id = self.active.id;
                    self.lsp_did_save(&uri);
                    self.rewatch_file(&path, cx);
                    self.multiplexer_host_on_buffer_updated(id);
                    self.run_hook("after-save-hook");
                    cx.notify();
                    format!("saved buffer {target:?}")
                } else {
                    let Some(idx) = self.inactive_index(&target) else {
                        return Err(format!("no buffer named {target:?}"));
                    };
                    let Some(path) = self.inactive[idx].path.clone() else {
                        return Err(format!("buffer {target:?} is not visiting a file"));
                    };
                    if crate::save::changed_on_disk(&path) {
                        return Err(format!(
                            "buffer {target:?} changed on disk since it was read"
                        ));
                    }
                    self.apply_inactive_save_hygiene(idx, cx);
                    let doc = &mut self.inactive[idx];
                    let bytes = doc
                        .save_bytes()
                        .map_err(|e| format!("failed to prepare {target:?}: {e}"))?;
                    crate::save::write_now(&path, &bytes)
                        .map_err(|e| format!("save failed for {target:?}: {e}"))?;
                    doc.mark_saved();
                    let uri = document_uri(doc);
                    let id = doc.id;
                    self.lsp_did_save(&uri);
                    self.rewatch_file(&path, cx);
                    self.multiplexer_host_on_buffer_updated(id);
                    cx.notify();
                    format!("saved buffer {target:?}")
                }
            }
            BufferOp::Kill { buffer } => {
                let target = buffer.unwrap_or_else(|| self.active.name.clone());
                if self.doc_by_name(&target).is_none() {
                    return Err(format!("no buffer named {target:?}"));
                }
                self.kill_buffer_named(&target, cx);
                format!("killed buffer {target:?}")
            }
            BufferOp::Rename { buffer, new_name } => {
                let target = buffer.unwrap_or_else(|| self.active.name.clone());
                if self.doc_by_name(&target).is_none() {
                    return Err(format!("no buffer named {target:?}"));
                }
                self.rename_buffer_named(&target, &new_name, cx)?;
                format!("renamed buffer {target:?} to {:?}", new_name.trim())
            }
        };
        self.publish_point();
        let layout = self.mcp_workspace_layout()?;
        Ok(format!("{summary}\n\n{layout}"))
    }

    /// `buffer_text`: a header describing the buffer, then its text (or a
    /// line range / tail slice of it), then optionally the overlay face spans.
    /// A grid shows its cells instead ([`grid_text`]).
    #[cfg(test)]
    pub(super) fn mcp_buffer_text(
        &self,
        name: Option<&str>,
        lines: Option<(usize, usize)>,
        tail_lines: Option<usize>,
        faces: bool,
    ) -> Result<String, String> {
        self.mcp_buffer_text_with_theme(name, lines, tail_lines, faces, None)
    }

    pub(super) fn mcp_buffer_text_with_theme(
        &self,
        name: Option<&str>,
        lines: Option<(usize, usize)>,
        tail_lines: Option<usize>,
        faces: bool,
        theme: Option<&crate::theme::Theme>,
    ) -> Result<String, String> {
        let (doc, current) = match name {
            None => (&self.active, true),
            Some(n) if n == self.active.name => (&self.active, true),
            Some(n) => (
                self.inactive
                    .iter()
                    .find(|d| d.name == n)
                    .ok_or_else(|| format!("no buffer named {n:?}"))?,
                false,
            ),
        };
        let buffer = &doc.buffer;
        let term = self.terminals.values().find(|t| t.buffer_name == doc.name);
        let term_full = term.map(|t| t.full_text());
        let total = if let Some(h) = doc.hex.as_deref() {
            let len = h.data.len();
            if len == 0 {
                0
            } else {
                len.div_ceil(h.view.row_width())
            }
        } else if let Some(g) = doc.grid.as_deref() {
            g.used().0
        } else if let Some(ref full) = term_full {
            full.split('\n').count()
        } else {
            buffer.line_count()
        };
        let byte_len = if let Some(h) = doc.hex.as_deref() {
            h.data.len()
        } else if let Some(ref full) = term_full {
            full.len()
        } else {
            buffer.len()
        };
        let mut out = format!(
            "buffer: {}\nmode: {}\nfile: {}\nlines: {total}  bytes: {byte_len}  modified: {}\n",
            doc.name,
            doc.modes.names().join(" "),
            doc.path
                .as_deref()
                .map_or("(none)".into(), |p| p.display().to_string()),
            doc.modified,
        );
        if let Some(h) = doc.hex.as_deref() {
            // A hex buffer holds binary bytes in `HexDoc`, not the text rope.
            out.push_str(&hex_text(h, lines, tail_lines));
            return Ok(out);
        }
        if let Some(g) = doc.grid.as_deref() {
            // A grid holds its data in cells, not text.
            out.push_str(&grid_text(g, lines, tail_lines, faces));
            return Ok(out);
        }
        if let (Some(term), Some(full)) = (term, term_full) {
            let sz = term.size();
            let prompts = term.prompt_line_indices();
            out.push_str(&format!(
                "terminal: {}x{}  title: {:?}  cwd: {}  exited: {}",
                sz.columns,
                sz.screen_lines,
                term.title,
                term.cwd
                    .as_deref()
                    .map_or("(none)".into(), |p| p.display().to_string()),
                term.exited,
            ));
            if let Some(code) = term.last_exit_code() {
                out.push_str(&format!("  last_exit_code: {code}"));
            }
            if !prompts.is_empty() {
                let list = prompts
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                out.push_str(&format!("  prompts: [{list}]"));
            }
            out.push('\n');
            let all_lines: Vec<&str> = full.split('\n').collect();
            let total_term_lines = all_lines.len();
            let (from, to) = match (lines, tail_lines) {
                (_, Some(n)) => (total_term_lines.saturating_sub(n), total_term_lines),
                (None, None) => (0, total_term_lines),
                (Some((s, e)), None) => (
                    s.min(total_term_lines),
                    e.min(total_term_lines).max(s.min(total_term_lines)),
                ),
            };
            if lines.is_some() || tail_lines.is_some() {
                out.push_str(&format!(
                    "showing lines {from}..{to} of {total_term_lines} (0-based)\n"
                ));
            }
            out.push_str("---\n");
            if from < to {
                out.push_str(&all_lines[from..to].join("\n"));
                out.push('\n');
            }
            return Ok(out);
        }
        if current {
            let point = self.point();
            let (line, col) = buffer.byte_to_position(point);
            out.push_str(&format!(
                "point: byte {point} (line {line}, column {col}, 0-based)\n"
            ));
        }
        let text = buffer.full_text();
        let (from, to) = match (lines, tail_lines) {
            (_, Some(n)) => (total.saturating_sub(n), total),
            (None, None) => (0, total),
            (Some((s, e)), None) => (s.min(total), e.min(total).max(s.min(total))),
        };
        let byte_range = if from >= total {
            text.len()..text.len()
        } else {
            let start = buffer.line_range(from).start;
            let end = if to >= total {
                text.len()
            } else {
                buffer.line_range(to).start
            };
            start..end
        };
        if lines.is_some() || tail_lines.is_some() {
            out.push_str(&format!(
                "showing lines {from}..{to} (bytes {}..{})\n",
                byte_range.start, byte_range.end
            ));
        }
        out.push_str("---\n");
        out.push_str(&text[byte_range.clone()]);
        if faces {
            out.push_str("\n--- faces (start end face, absolute byte offsets)\n");
            for (r, f) in &doc.overlays.faces {
                if r.end > byte_range.start && r.start < byte_range.end {
                    let undef = if theme.is_some_and(|t| !t.has_face(f.as_ref())) {
                        " (undefined)"
                    } else {
                        ""
                    };
                    out.push_str(&format!("{} {} {f}{undef}\n", r.start, r.end));
                }
            }
            let mut lfaces: Vec<(usize, &str)> = doc
                .line_faces
                .iter()
                .filter(|&(&ln, _)| ln >= from && ln < to)
                .map(|(&ln, f)| (ln, f.as_ref()))
                .collect();
            lfaces.sort_unstable_by_key(|&(ln, _)| ln);
            if !lfaces.is_empty() {
                out.push_str("--- line faces (line face)\n");
                for (ln, f) in lfaces {
                    let undef = if theme.is_some_and(|t| !t.has_face(f)) {
                        " (undefined)"
                    } else {
                        ""
                    };
                    out.push_str(&format!("{ln} {f}{undef}\n"));
                }
            }
            let mut decs = Vec::new();
            for fold in &doc.overlays.folds {
                if fold.end > from && fold.start < to {
                    decs.push(format!("fold {}..{}", fold.start, fold.end));
                }
            }
            let mut scales: Vec<(usize, f32)> = doc
                .overlays
                .scales
                .iter()
                .filter(|&(&ln, _)| ln >= from && ln < to)
                .map(|(&ln, &s)| (ln, s))
                .collect();
            scales.sort_unstable_by_key(|&(ln, _)| ln);
            for (ln, s) in scales {
                decs.push(format!("scale line {ln}: {s:.2}x"));
            }
            let mut dots: Vec<(usize, &str)> = doc
                .gutter_dots
                .iter()
                .filter(|&(&ln, _)| ln >= from && ln < to)
                .map(|(&ln, f)| (ln, f.as_ref()))
                .collect();
            dots.sort_unstable_by_key(|&(ln, _)| ln);
            for (ln, f) in dots {
                let undef = if theme.is_some_and(|t| !t.has_face(f)) {
                    " (undefined)"
                } else {
                    ""
                };
                decs.push(format!("gutter-dot line {ln}: {f}{undef}"));
            }
            let mut icons: Vec<_> = doc
                .line_icons
                .iter()
                .filter(|&(&ln, _)| ln >= from && ln < to)
                .map(|(&ln, v)| (ln, v.as_slice()))
                .collect();
            icons.sort_unstable_by_key(|&(ln, _)| ln);
            for (ln, list) in icons {
                for (col, icon, face) in list {
                    let fs = face.as_deref().unwrap_or("");
                    decs.push(
                        format!("icon line {ln} col {col}: {icon} {fs}")
                            .trim_end()
                            .to_string(),
                    );
                }
            }
            let mut imgs: Vec<(usize, &PathBuf, usize)> = doc
                .line_images
                .iter()
                .filter(|&(&ln, _)| ln >= from && ln < to)
                .map(|(&ln, (p, w))| (ln, p, *w))
                .collect();
            imgs.sort_unstable_by_key(|&(ln, _, _)| ln);
            for (ln, p, w) in imgs {
                decs.push(format!("image line {ln}: {} (max-width {w})", p.display()));
            }
            if !decs.is_empty() {
                out.push_str("--- decorations\n");
                for d in decs {
                    out.push_str(&d);
                    out.push('\n');
                }
            }
        }
        Ok(out)
    }

    /// `M-x mcp-server-info`: how to connect, plus the request log.
    pub(super) fn show_mcp_server_info(&mut self, cx: &mut Context<Self>) {
        let mut text = String::from("MCP server — for debugging and package development\n\n");
        match &self.mcp {
            Some(m) => {
                let url = format!("http://127.0.0.1:{}/mcp", m.server.port);
                text.push_str(&format!(
                    "Status: listening on {url}\n\n\
                     Connect Claude Code:\n\n  \
                     claude mcp add --transport http macros {url} \\\n    \
                     --header \"Authorization: Bearer {}\"\n\n\
                     Tools: {}.\n\
                     `eval` runs code in this editor, so the token is required on every\n\
                     request and only local connections are accepted.\n\n\
                     Stop with M-x mcp-server-stop or (set-option \"mcp-server\" #f).\n",
                    m.token,
                    crate::mcp::tool_names().collect::<Vec<_>>().join(", "),
                ));
            }
            None => text.push_str(
                "Status: off (the default)\n\n\
                 Start it with M-x mcp-server-start, or in init.scm:\n\n  \
                 (set-option \"mcp-server\" #t)\n  \
                 (set-option \"mcp-server-port\" 7811)     ; optional, the default\n  \
                 (set-option \"mcp-server-token\" \"...\")  ; optional; else generated\n\n\
                 The generated token is kept in mcp-token in the config directory.\n",
            ),
        }
        text.push_str("\nLog:\n");
        text.push_str(&self.mcp_log.join("\n"));
        text.push('\n');
        self.apply_command(
            EditorCommand::RenderBuffer {
                name: "*mcp-server*".into(),
                mode: "help-mode".into(),
                text,
                line_faces: Vec::new(),
                quiet: false,
            },
            cx,
        );
    }
}

/// Render a [`WindowLayout`] split tree as a compact S-expression string for
/// `workspace_layout`.
fn format_window_layout(layout: &WindowLayout) -> String {
    match layout {
        WindowLayout::Leaf(id) => format!("(leaf {id})"),
        WindowLayout::Split {
            axis, ratio, a, b, ..
        } => {
            let kind = match axis {
                SplitAxis::Horizontal => "hsplit",
                SplitAxis::Vertical => "vsplit",
            };
            format!(
                "({kind} {ratio:.2} {} {})",
                format_window_layout(a),
                format_window_layout(b)
            )
        }
    }
}

/// Rows `buffer_text` shows of a grid when no line range is given.
const GRID_TEXT_ROWS: usize = 1000;

/// Rows `buffer_text` shows of a hex buffer when no line range is given.
const HEX_TEXT_ROWS: usize = 1000;

/// A hex buffer as `buffer_text` shows it: byte length, layout/mode metadata,
/// cursor offset and optional selection, then classic hex + ASCII rows
/// (`lines` picks 0-based rows, capped at [`HEX_TEXT_ROWS`] by default).
fn hex_text(
    h: &super::hexbuf::HexDoc,
    lines: Option<(usize, usize)>,
    tail_lines: Option<usize>,
) -> String {
    let bytes = h.data.bytes();
    let len = bytes.len();
    let width = h.view.row_width();
    let group = h.view.group.max(1);
    let total_rows = if len == 0 { 0 } else { len.div_ceil(width) };
    let digits = super::hexbuf::offset_digits(len);
    let mut out = format!(
        "hex: {len} bytes  row_width: {width}  group: {group}  insert: {}  endian: {}\n",
        h.view.insert,
        if h.view.big_endian { "big" } else { "little" },
    );
    let cursor = h.view.cursor.min(len);
    out.push_str(&format!("point: 0x{cursor:0digits$x} ({cursor})"));
    if let Some(sel) = h.view.selection(len) {
        out.push_str(&format!(
            "  selection: 0x{:0digits$x}..0x{:0digits$x} ({} bytes)",
            sel.start,
            sel.end,
            sel.len()
        ));
    }
    out.push('\n');
    let (from, to) = match (lines, tail_lines) {
        (_, Some(n)) => (total_rows.saturating_sub(n), total_rows),
        (Some((s, e)), None) => (s.min(total_rows), e.min(total_rows).max(s.min(total_rows))),
        (None, None) => (0, total_rows.min(HEX_TEXT_ROWS)),
    };
    if lines.is_some() || tail_lines.is_some() || to < total_rows {
        out.push_str(&format!(
            "showing rows {from}..{to} of {total_rows} (start_line/end_line/tail_lines pick rows)\n"
        ));
    }
    out.push_str("---\n");
    let sep = super::hexbuf::sep_every(group);
    let hex_col_w = super::hexbuf::hex_chars(width, group);
    for row in from..to {
        let start = row * width;
        let end = (start + width).min(len);
        out.push_str(&format!("{start:0digits$x}  "));
        let mut hex_col = String::with_capacity(hex_col_w);
        let mut ascii_col = String::with_capacity(width);
        for (i, &b) in bytes[start..end].iter().enumerate() {
            if i > 0 {
                hex_col.push(' ');
                if i % sep == 0 {
                    hex_col.push(' ');
                }
            }
            hex_col.push_str(&format!("{b:02x}"));
            ascii_col.push(if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            });
        }
        while hex_col.len() < hex_col_w {
            hex_col.push(' ');
        }
        out.push_str(&hex_col);
        out.push_str("  |");
        out.push_str(&ascii_col);
        out.push_str("|\n");
    }
    out
}

/// A grid as `buffer_text` shows it: what it is and where the cursor is,
/// then its cells as tab-separated rows (`lines` picks rows, 0-based), each
/// led by its row number and under a row of column letters. Cells show what
/// the grid shows (a formula's result); the formulas follow, and with
/// `faces`, the cells formatted by hand.
fn grid_text(
    g: &super::grid::GridDoc,
    lines: Option<(usize, usize)>,
    tail_lines: Option<usize>,
    faces: bool,
) -> String {
    use sheets::grid::cellfmt::color_name;
    use sheets::grid::view::{cell_name, col_name, range_name};
    let (rows, cols) = g.used();
    let mut out = format!(
        "grid: {rows} rows x {cols} columns, header row: {}\n",
        if g.wb.header(super::grid::SHEET) {
            "yes"
        } else {
            "no"
        }
    );
    if let Some(name) = g.xlsx.sheets.get(g.xlsx.sheet) {
        out.push_str(&format!(
            "sheet: {name} ({} of {}; all: {})\n",
            g.xlsx.sheet + 1,
            g.xlsx.sheets.len(),
            g.xlsx.sheets.join(", ")
        ));
    }
    let (cr, cc) = g.view.cursor;
    out.push_str(&format!(
        "cursor: {} (row {cr}, column {cc}, 0-based)",
        cell_name(cr, cc)
    ));
    if g.view.anchor.is_some() {
        out.push_str(&format!("  selection: {}", range_name(&g.selection())));
    }
    out.push('\n');
    if let Some(only) = g.view.rows.only() {
        out.push_str(&format!(
            "filtered: {} of {rows} rows shown\n",
            only.shown.len()
        ));
    }
    let (from, to) = match (lines, tail_lines) {
        (_, Some(n)) => (rows.saturating_sub(n), rows),
        (Some((s, e)), None) => (s.min(rows), e.min(rows).max(s.min(rows))),
        (None, None) => (0, rows.min(GRID_TEXT_ROWS)),
    };
    if lines.is_some() || tail_lines.is_some() || to < rows {
        out.push_str(&format!(
            "showing rows {from}..{to} of {rows} (start_line/end_line/tail_lines pick rows)\n"
        ));
    }
    // Tabs and newlines inside a cell would break the layout.
    let clean = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('\t', "\\t")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    };
    out.push_str("---\n");
    out.push_str(
        &(0..cols)
            .map(|c| format!("\t{}", col_name(c)))
            .collect::<String>(),
    );
    out.push('\n');
    let mut formulas = Vec::new();
    for r in from..to {
        out.push_str(&(r + 1).to_string());
        // A row a filter hides is listed, marked.
        if !g.row_shown(r) {
            out.push_str(" (hidden)");
        }
        for c in 0..cols {
            out.push('\t');
            out.push_str(&clean(&g.displayed_cell(r, c)));
            if g.is_formula_at(r, c) {
                formulas.push((r, c));
            }
        }
        out.push('\n');
    }
    if !formulas.is_empty() {
        out.push_str("--- formulas (cell: formula)\n");
        for (r, c) in formulas {
            out.push_str(&format!(
                "{}: {}\n",
                cell_name(r, c),
                clean(&g.source(r, c))
            ));
        }
    }
    if faces && !g.formats.is_empty() {
        let mut cells: Vec<(usize, usize)> = g
            .formats
            .positions()
            .filter(|&(r, _)| (from..to).contains(&r))
            .collect();
        cells.sort_unstable();
        if !cells.is_empty() {
            out.push_str("--- formatting (cell: bold, text color, fill, number format, wrap)\n");
            for (r, c) in cells {
                let f = g.formats.get(r, c);
                let color = |i: Option<u8>| i.map_or("none", color_name);
                out.push_str(&format!(
                    "{}: {}, {}, {}, {}, {}\n",
                    cell_name(r, c),
                    if f.bold { "bold" } else { "normal" },
                    color(f.text),
                    color(f.fill),
                    f.num
                        .map_or_else(|| "General".into(), |n| n.code().to_string()),
                    if f.wrap { "wrap" } else { "no wrap" }
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use gpui::{Entity, TestAppContext};

    use super::*;

    fn setup(cx: &mut TestAppContext) -> Entity<Editor> {
        crate::editor::test_context(cx);
        cx.new(Editor::new)
    }

    /// Make a new buffer active, keeping the previous one open.
    fn open_active(e: &mut Editor, name: &str, path: Option<PathBuf>, text: &str) {
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document(name.into(), path, text));
    }

    /// Answer `make`'s request on the foreground and return the reply.
    fn ask<T>(
        e: &mut Editor,
        cx: &mut Context<Editor>,
        make: impl FnOnce(Sender<T>) -> McpRequest,
    ) -> T {
        let (tx, rx) = channel();
        e.on_mcp_request(make(tx), cx);
        rx.recv().expect("a reply")
    }

    fn state(buffer: &str, text_hash: u64) -> KeyState {
        KeyState {
            buffer: buffer.into(),
            modes: "fundamental-mode".into(),
            state: "emacs".into(),
            point: 4,
            line: 1,
            column: 2,
            current_line: "ab\tc".into(),
            text_hash,
            pending: String::new(),
            minibuffer: None,
            helm: None,
            transient: None,
            echo_area: String::new(),
            echo_count: 0,
            tab_group_id: 1,
            tab_group_label: "Default".into(),
            tab_group_count: 1,
            pane_id: 0,
            pane_count: 1,
            zoomed_pane: None,
            pending_opens: 0,
        }
    }

    #[gpui::test]
    fn buffer_text_describes_the_active_buffer(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            let path = PathBuf::from("/nonexistent/notes.txt");
            open_active(e, "notes.txt", Some(path.clone()), "one\ntwo\nthree\n");
            e.goto(5, cx);
            let modes = e.active.modes.names().join(" ");
            let out = e.mcp_buffer_text(None, None, None, false).unwrap();
            assert_eq!(
                out,
                format!(
                    "buffer: notes.txt\nmode: {modes}\nfile: {}\n\
                     lines: 4  bytes: 14  modified: false\n\
                     point: byte 5 (line 1, column 1, 0-based)\n\
                     ---\none\ntwo\nthree\n",
                    path.display()
                )
            );
            // Naming the active buffer is the same as naming none.
            assert_eq!(
                e.mcp_buffer_text(Some("notes.txt"), None, None, false),
                Ok(out)
            );
        });
    }

    #[gpui::test]
    fn buffer_text_line_ranges_clamp(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, _| {
            open_active(e, "l.txt", None, "a\nb\nc\nd\n");
            let body = |e: &Editor, lines| {
                let out = e.mcp_buffer_text(None, Some(lines), None, false).unwrap();
                let (head, text) = out.split_once("---\n").unwrap();
                let shown = head.lines().find(|l| l.starts_with("showing")).unwrap();
                (shown.to_string(), text.to_string())
            };
            assert_eq!(
                body(e, (1, 3)),
                ("showing lines 1..3 (bytes 2..6)".into(), "b\nc\n".into())
            );
            // Past the end: clamped to the line count (a trailing newline
            // makes a fifth, empty line).
            assert_eq!(
                body(e, (3, 99)),
                ("showing lines 3..5 (bytes 6..8)".into(), "d\n".into())
            );
            assert_eq!(
                body(e, (40, 50)),
                ("showing lines 5..5 (bytes 8..8)".into(), String::new())
            );
            // An inverted range is empty, not a panic.
            assert_eq!(
                body(e, (3, 1)),
                ("showing lines 3..3 (bytes 6..6)".into(), String::new())
            );
        });
    }

    #[gpui::test]
    fn buffer_text_lists_faces_in_the_range(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, _| {
            open_active(e, "f.txt", None, "red\ngreen\nblue\n");
            e.active.overlays.faces = vec![
                (0..3, "error".into()),
                (4..9, "success".into()),
                (10..14, "link".into()),
            ];
            let out = e.mcp_buffer_text(None, Some((1, 2)), None, true).unwrap();
            let faces = out
                .split_once("--- faces (start end face, absolute byte offsets)\n")
                .unwrap()
                .1;
            assert_eq!(faces, "4 9 success\n");
            assert!(
                !e.mcp_buffer_text(None, None, None, false)
                    .unwrap()
                    .contains("--- faces")
            );
        });
    }

    #[gpui::test]
    fn buffer_text_reads_other_buffers_by_name(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            open_active(e, "first.txt", None, "first\n");
            e.active.modified = true;
            open_active(e, "second.txt", None, "second\n");
            let out = e
                .mcp_buffer_text(Some("first.txt"), None, None, false)
                .unwrap();
            assert!(out.starts_with("buffer: first.txt\n"), "{out}");
            assert!(out.contains("file: (none)\n"), "{out}");
            assert!(out.contains("modified: true\n"), "{out}");
            // Point belongs to the active buffer only.
            assert!(!out.contains("point:"), "{out}");
            assert!(out.ends_with("---\nfirst\n"), "{out}");
            assert_eq!(
                e.mcp_buffer_text(Some("nope"), None, None, false),
                Err("no buffer named \"nope\"".into())
            );
            // The request carries the same answer back.
            let reply = ask(e, cx, |reply| McpRequest::BufferText {
                name: Some("second.txt".into()),
                terminal_id: None,
                lines: None,
                tail_lines: None,
                faces: false,
                reply,
            });
            assert!(reply.unwrap().ends_with("---\nsecond\n"));

            // Unknown terminal_id reports a clean error.
            let missing_term = ask(e, cx, |reply| McpRequest::BufferText {
                name: None,
                terminal_id: Some(999),
                lines: None,
                tail_lines: None,
                faces: false,
                reply,
            });
            assert_eq!(missing_term, Err("no terminal #999".into()));
        });
    }

    #[gpui::test]
    fn list_buffers_marks_the_current_one(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            open_active(e, "a.txt", Some(PathBuf::from("/nonexistent/a.txt")), "");
            open_active(e, "b.txt", None, "");
            let list = ask(e, cx, |reply| McpRequest::ListBuffers {
                grouped: false,
                reply,
            })
            .unwrap();
            let lines: Vec<&str> = list.lines().collect();
            assert!(lines[0].starts_with("* b.txt  ["), "{list}");
            assert!(!lines[0].contains("/nonexistent"), "{list}");
            let a = lines
                .iter()
                .find(|l| l.contains("a.txt"))
                .unwrap_or_else(|| panic!("{list}"));
            assert!(a.starts_with("  a.txt  ["), "{list}");
            assert!(a.ends_with("]  /nonexistent/a.txt"), "{list}");
            assert_eq!(lines.len(), 1 + e.inactive.len());
        });
    }

    #[gpui::test]
    fn apply_returns_what_the_batch_echoed(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            e.messages.clear();
            e.echo("before", cx);
            let echoed = ask(e, cx, |reply| {
                McpRequest::Apply(
                    vec![
                        EditorCommand::Message("one".into()),
                        EditorCommand::Message("two".into()),
                    ],
                    reply,
                )
            });
            assert_eq!(echoed, ["one", "two"]);
            // The log keeps everything, in order.
            assert_eq!(e.messages.join("|"), "before|one|two");
            // An empty batch echoes nothing.
            let echoed = ask(e, cx, |reply| McpRequest::Apply(vec![], reply));
            assert!(echoed.is_empty());
        });
    }

    #[gpui::test]
    fn messages_returns_the_newest(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            e.messages.clear();
            assert_eq!(
                ask(e, cx, |r| McpRequest::Messages(5, r)),
                Ok("(no messages)".into())
            );
            for m in ["a", "b", "c"] {
                e.echo(m, cx);
            }
            assert_eq!(
                ask(e, cx, |r| McpRequest::Messages(2, r)),
                Ok("b\nc".into())
            );
            assert_eq!(
                ask(e, cx, |r| McpRequest::Messages(10, r)),
                Ok("a\nb\nc".into())
            );
        });
    }

    #[gpui::test]
    fn small_requests(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            ask(e, cx, McpRequest::PublishPoint);
            // Keystrokes go through the window, never through here.
            let ks = Keystroke::parse("a").unwrap();
            let r = ask(e, cx, |reply| McpRequest::PressKey(ks, reply));
            assert!(r.unwrap_err().contains("internal"));
            e.on_mcp_request(McpRequest::Log("tools/call eval".into()), cx);
            let last = e.mcp_log.last().unwrap();
            assert!(last.ends_with(" tools/call eval"), "{last}");
            let s = ask(e, cx, McpRequest::KeyState);
            assert_eq!(s, e.key_state());
        });
    }

    #[gpui::test]
    fn key_state_reports_point_and_line(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            open_active(e, "k.txt", None, "first\nsecond line\n");
            e.goto(9, cx);
            let s = e.key_state();
            assert_eq!(s.state(), "emacs");
            assert_eq!(s.position(), (9, 1, 3));
            assert_eq!(s.current_line(), "second line");
            assert_eq!(s.pending(), "");
            assert_eq!(s.prompt(), None);
            // Point at the very end (the empty last line) is still valid.
            e.goto(18, cx);
            let end = e.key_state();
            assert_eq!(end.position(), (18, 2, 0));
            assert_eq!(end.current_line(), "");
            // The hash moves with the text.
            let point = e.point();
            e.replace_whole_buffer("first\nsecond line!\n", point, cx);
            assert_ne!(e.key_state().text_hash, end.text_hash);
            e.evil = EvilState::Visual;
            assert_eq!(e.key_state().state(), "evil visual");
            e.modal_helix = true;
            assert_eq!(e.key_state().state(), "helix visual");
        });
    }

    #[gpui::test]
    fn key_state_tracks_hex_and_grid_cursor_and_edits(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            // Hex buffer: key_state tracks byte offset and detects byte edits.
            e.open_hex(
                "h.bin".into(),
                PathBuf::from("/tmp/h.bin"),
                vec![0x01, 0x02],
                cx,
            );
            let before = e.key_state();
            assert_eq!(before.position(), (0, 0, 0));
            assert!(before.current_line().contains("0x00000000"), "{before:?}");
            e.active
                .hex
                .as_mut()
                .unwrap()
                .data
                .type_byte(0, 0xFF, false, 0);
            e.active.hex.as_mut().unwrap().view.cursor = 1;
            let after = e.key_state();
            assert_eq!(after.position(), (1, 0, 1));
            assert_ne!(after.text_hash, before.text_hash);

            // Grid buffer: key_state tracks cursor cell and detects cell edits.
            e.open_grid(
                "g.csv".into(),
                PathBuf::from("/tmp/g.csv"),
                b"A,B\n1,2\n".to_vec(),
                cx,
            );
            let g_before = e.key_state();
            assert_eq!(g_before.position(), (0, 0, 0));
            assert_eq!(g_before.current_line(), "A");
            let grid = e.active.grid.as_mut().unwrap();
            grid.wb
                .set_cells(super::grid::SHEET, &[(1, 1, "42".into())]);
            grid.view.cursor = (1, 1);
            let g_after = e.key_state();
            assert_eq!(g_after.position(), (1, 1, 1));
            assert_eq!(g_after.current_line(), "42");
            assert_ne!(g_after.text_hash, g_before.text_hash);
        });
    }

    #[test]
    fn key_names_use_emacs_notation() {
        let names: Vec<String> =
            parse_keys("C-x M-f s-v C-M-a RET SPC TAB ESC DEL <left> <f12> A a")
                .unwrap()
                .iter()
                .map(key_name)
                .collect();
        assert_eq!(
            names,
            [
                "C-x", "M-f", "s-v", "C-M-a", "RET", "SPC", "TAB", "ESC", "DEL", "<left>", "<f12>",
                "A", "a"
            ]
        );
        assert_eq!(key_name(&Keystroke::parse("shift-tab").unwrap()), "S-TAB");
        assert_eq!(
            key_name(&Keystroke::parse("shift-left").unwrap()),
            "S-<left>"
        );
        assert!(is_function_key("f1") && is_function_key("f24"));
        assert!(!is_function_key("f0") && !is_function_key("f25") && !is_function_key("fx"));
        assert!(parse_keys("<f25>").is_err());
        assert!(parse_keys("ctrl-nope").is_err());
    }

    #[test]
    fn key_report_says_what_changed() {
        let keys = parse_keys("C-x b").unwrap();
        let before = state("a.txt", 1);
        let mut after = state("a.txt", 2);
        after.echo_area = "Saved".into();
        assert_eq!(
            key_report(&keys, &before, &after, "Saved\nDone"),
            "pressed: C-x b (2 key(s))\n\
             buffer: a.txt  [fundamental-mode]\n\
             state: emacs\n\
             point: byte 4 (line 1, column 2, 0-based)\n\
             line: \"ab\\tc\"\n\
             text changed: yes\n\
             echo area: Saved\n\
             messages:\n  Saved\n  Done"
        );
        let same = key_report(&keys, &before, &state("a.txt", 1), "");
        assert!(same.ends_with("text changed: no"), "{same}");

        let mut other = state("b.txt", 9);
        other.pending = "C-x".into();
        other.minibuffer = Some("Find file: ~/".into());
        other.helm = Some("M-x ".into());
        let report = key_report(&keys, &before, &other, "");
        assert!(report.contains("buffer: b.txt (was a.txt)  ["), "{report}");
        assert!(
            report.contains("text changed: (different buffer)\n"),
            "{report}"
        );
        assert!(report.contains("pending prefix: C-x\n"), "{report}");
        assert!(report.contains("minibuffer: Find file: ~/\n"), "{report}");
        assert!(report.ends_with("helm: M-x"), "{report}");
    }

    #[gpui::test]
    fn server_info_explains_how_to_start_it(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            e.mcp_log.push("12:00:00 server stopped".into());
            e.show_mcp_server_info(cx);
            assert_eq!(e.active.name, "*mcp-server*");
            let text = e.active.buffer.full_text();
            assert!(text.contains("Status: off (the default)"), "{text}");
            assert!(text.contains("(set-option \"mcp-server\" #t)"), "{text}");
            assert!(text.ends_with("Log:\n12:00:00 server stopped\n"), "{text}");
        });
    }

    #[gpui::test]
    fn buffer_text_renders_hex_buffers_with_metadata_and_row_slice(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, _| {
            let mut bytes: Vec<u8> = (0u8..32).collect();
            bytes.extend_from_slice(b"HELLO_HEX!");
            open_active(e, "sample.bin", None, "");
            e.active.hex = Some(Box::new(super::super::hexbuf::HexDoc::new(bytes)));

            let full = e.mcp_buffer_text(None, None, None, false).unwrap();
            assert!(full.contains("lines: 3  bytes: 42"), "{full}");
            assert!(full.contains("hex: 42 bytes  row_width: 16"), "{full}");
            assert!(
                full.contains(
                    "00000000  00 01 02 03 04 05 06 07  08 09 0a 0b 0c 0d 0e 0f  |................|"
                ),
                "{full}"
            );
            assert!(
                full.contains("00000020  48 45 4c 4c 4f 5f 48 45  58 21"),
                "{full}"
            );
            assert!(full.contains("|HELLO_HEX!|"), "{full}");

            let slice = e.mcp_buffer_text(None, Some((2, 3)), None, false).unwrap();
            assert!(slice.contains("showing rows 2..3 of 3"), "{slice}");
            let body = slice.split_once("---\n").unwrap().1;
            assert!(body.contains("00000020"), "{body}");
            assert!(!body.contains("00000000"), "{body}");

            let tail = e.mcp_buffer_text(None, None, Some(1), false).unwrap();
            assert!(tail.contains("showing rows 2..3 of 3"), "{tail}");
            let tail_body = tail.split_once("---\n").unwrap().1;
            assert!(tail_body.contains("|HELLO_HEX!|"), "{tail_body}");
            assert!(!tail_body.contains("00000000"), "{tail_body}");
        });
    }

    #[gpui::test]
    fn batched_mcp_options_reconcile_once_on_final_port_and_token(cx: &mut TestAppContext) {
        let ed = setup(cx);
        // Grab an ephemeral free port so the test never collides with 7811.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        ed.update(cx, |e, cx| {
            // Order matches M-x mcp-server-info docs: enable first, then port + token.
            e.run_script_blocking(
                &format!(
                    r#"(set-option "mcp-server" #t)
                       (set-option "mcp-server-port" {port})
                       (set-option "mcp-server-token" "batched-test-token-1234567890")"#
                ),
                cx,
            );
            let state = e.mcp.as_ref().expect("mcp server started");
            assert_eq!(state.server.port, port);
            assert_eq!(state.token, "batched-test-token-1234567890");
            // Must have started exactly once (no transient bind on default port 7811).
            let log = e.mcp_log.join("\n");
            let listening_count = log.matches("listening on ").count();
            assert_eq!(listening_count, 1, "expected 1 start in log:\n{log}");
            assert!(log.contains(&format!("127.0.0.1:{port}")), "{log}");
            assert!(!log.contains("127.0.0.1:7811"), "{log}");

            e.run_script_blocking(r#"(set-option "mcp-server" #f)"#, cx);
            assert!(e.mcp.is_none());
        });
    }

    #[gpui::test]
    fn workspace_layout_and_grouped_list_buffers_report_panes_zoom_and_flags(
        cx: &mut TestAppContext,
    ) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            open_active(
                e,
                "alpha.rs",
                Some(PathBuf::from("/tmp/alpha.rs")),
                "fn a() {}\n",
            );
            e.active.modified = true;
            open_active(e, "beta.rs", None, "fn b() {}\n");
            open_active(e, "unattached.txt", None, "orphan\n");

            // Show alpha.rs in pane 0, split right to show beta.rs in pane 1,
            // and zoom pane 1.
            e.switch_to_buffer_in_current_pane("alpha.rs", true, cx);
            let p0 = e.selected_pane;
            e.split_window_ratio(SplitAxis::Horizontal, 0.4, cx);
            let p1 = e
                .layout
                .leaves()
                .into_iter()
                .find(|&id| id != p0)
                .expect("second pane");
            e.select_pane(p1, cx);
            e.switch_to_buffer_in_current_pane("beta.rs", true, cx);
            e.pane_header_toggle_zoom(p1, cx);

            // Create a second tab group, then mark background `beta.rs` as
            // having an unread completion (focusing clears unread flags).
            e.new_workspace_tab(cx);
            let g2_id = e.workspace_tabs[e.active_workspace_idx].id;
            if let Some(doc) = e.inactive.iter_mut().find(|d| d.name == "beta.rs") {
                doc.has_unread_completion = true;
            }

            let layout = ask(e, cx, McpRequest::WorkspaceLayout).unwrap();
            assert!(layout.contains("tab groups: 2"), "{layout}");
            assert!(layout.contains(&format!("active: #{g2_id}")), "{layout}");
            assert!(
                layout.contains(&format!("(hsplit 0.40 (leaf {p0}) (leaf {p1}))")),
                "{layout}"
            );
            assert!(layout.contains(&format!("(zoomed: pane {p1})")), "{layout}");
            assert!(
                layout.contains("alpha.rs") && layout.contains("(modified)"),
                "{layout}"
            );
            assert!(
                layout.contains("beta.rs") && layout.contains("(zoomed, unread)"),
                "{layout}"
            );
            assert!(
                layout.contains("unattached buffers:\n") && layout.contains("unattached.txt"),
                "{layout}"
            );

            let grouped = ask(e, cx, |reply| McpRequest::ListBuffers {
                grouped: true,
                reply,
            })
            .unwrap();
            assert!(grouped.contains("tab group #"), "{grouped}");
            assert!(
                grouped.contains(&format!("(zoomed: pane {p1})")),
                "{grouped}"
            );
            assert!(grouped.contains("other buffers:"), "{grouped}");
            assert!(grouped.contains("unattached.txt"), "{grouped}");
        });
    }

    #[gpui::test]
    fn manage_layout_splits_focuses_zooms_moves_balances_and_switches_tab_groups(
        cx: &mut TestAppContext,
    ) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            open_active(e, "one.rs", None, "1\n");
            open_active(e, "two.rs", None, "2\n");
            open_active(e, "three.rs", None, "3\n");
            e.switch_to_buffer_in_current_pane("one.rs", true, cx);

            let g1 = e.workspace_tabs[e.active_workspace_idx].id;
            let p0 = e.selected_pane;

            // Cannot close or zoom the sole pane.
            assert!(
                ask(e, cx, |reply| McpRequest::ManageLayout(
                    LayoutOp::ClosePane {
                        pane_id: None,
                        target: TabGroupTarget::default(),
                    },
                    reply
                ))
                .is_err()
            );
            assert!(
                ask(e, cx, |reply| McpRequest::ManageLayout(
                    LayoutOp::ToggleZoom {
                        pane_id: None,
                        target: TabGroupTarget::default(),
                    },
                    reply
                ))
                .is_err()
            );

            // Split right with custom ratio and buffer name.
            let out = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitRight {
                        pane_id: Some(p0),
                        ratio: Some(0.35),
                        buffer: Some("two.rs".into()),
                        new_buffer: false,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            let p1 = e.selected_pane;
            assert_ne!(p1, p0);
            assert_eq!(e.active.name, "two.rs");
            assert!(
                out.contains(&format!("(hsplit 0.35 (leaf {p0}) (leaf {p1}))")),
                "{out}"
            );

            // Split below from p1 showing three.rs.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitBelow {
                        pane_id: Some(p1),
                        ratio: None,
                        buffer: Some("three.rs".into()),
                        new_buffer: false,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            let p2 = e.selected_pane;
            assert_eq!(e.active.name, "three.rs");
            assert_eq!(e.layout.leaves().len(), 3);

            // Toggle zoom on and off.
            let zoomed = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::ToggleZoom {
                        pane_id: Some(p2),
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.zoomed_pane(), Some(p2));
            assert!(zoomed.contains(&format!("(zoomed: pane {p2})")), "{zoomed}");
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::ToggleZoom {
                        pane_id: Some(p2),
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.zoomed_pane(), None);

            // Focus by direction and move p2 to split p0 on bottom.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::FocusPane {
                        pane_id: None,
                        direction: Some("left".into()),
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.selected_pane, p0);

            let moved = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::MovePane {
                        pane_id: Some(p2),
                        target_pane_id: p0,
                        side: "bottom".into(),
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.selected_pane, p2);
            assert!(
                moved.contains(&format!("(vsplit 0.50 (leaf {p0}) (leaf {p2}))")),
                "{moved}"
            );

            // Balance restores even 0.50 split ratios.
            let balanced = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::Balance {
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert!(!balanced.contains("0.35"), "{balanced}");

            // Close p2, leaving p0 and p1.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::ClosePane {
                        pane_id: Some(p2),
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.layout.leaves().len(), 2);

            // Create a new tab group, switch back by id + pane_id, then close the second group.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(LayoutOp::NewTabGroup, reply)
            })
            .unwrap();
            let g2 = e.workspace_tabs[e.active_workspace_idx].id;
            assert_ne!(g2, g1);

            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SwitchTabGroup {
                        tab_group_id: Some(g1),
                        terminal_id: None,
                        direction: None,
                        pane_id: Some(p0),
                        buffer: None,
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, g1);
            assert_eq!(e.selected_pane, p0);

            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::CloseTabGroup {
                        tab_group_id: Some(g2),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.workspace_tabs.len(), 1);

            // Close other panes reduces active group to 1 pane.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::CloseOtherPanes {
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.layout.leaves().len(), 1);
        });
    }

    #[test]
    fn key_report_includes_tab_group_and_pane_context_when_multi() {
        let keys = parse_keys("C-x o").unwrap();
        let mut before = state("a.rs", 1);
        before.tab_group_id = 1;
        before.tab_group_label = "Default".into();
        before.tab_group_count = 2;
        before.pane_id = 0;
        before.pane_count = 2;

        let mut after = state("b.rs", 2);
        after.tab_group_id = 2;
        after.tab_group_label = "macros".into();
        after.tab_group_count = 2;
        after.pane_id = 1;
        after.pane_count = 2;
        after.zoomed_pane = Some(1);

        let report = key_report(&keys, &before, &after, "");
        assert!(
            report.contains("tab group: #2 \"macros\" (2 group(s)) (was #1 \"Default\")\n"),
            "{report}"
        );
        assert!(
            report.contains("pane: 1 (2 pane(s)) (was pane 0), zoomed: pane 1\n"),
            "{report}"
        );
    }

    #[gpui::test]
    fn scheme_window_zoom_close_tab_group_and_move_split_commands(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            open_active(e, "main.rs", None, "fn main() {}\n");
            let p0 = e.selected_pane;
            e.run_script_blocking("(split-window-right)", cx);
            let p1 = e
                .layout
                .leaves()
                .into_iter()
                .find(|&id| id != p0)
                .expect("split pane");
            e.publish_point();

            // Initially unzoomed; toggle-window-zoom zooms the selected pane.
            let (_, val, err) = e.script.action_handle().eval_sync("(window-zoomed?)");
            assert_eq!(err, None);
            assert_eq!(val.as_deref(), Some("#f"));

            e.run_script_blocking("(toggle-window-zoom)", cx);
            e.publish_point();
            assert_eq!(e.zoomed_pane(), Some(p0));
            let (_, val, _) = e.script.action_handle().eval_sync("(window-zoomed?)");
            assert_eq!(val.as_deref(), Some("#t"));
            let (_, zval, _) = e.script.action_handle().eval_sync("(zoomed-window)");
            assert_eq!(zval.as_deref(), Some(p0.to_string().as_str()));

            // move-window-to-split re-docks p1 below p0 and clears zoom.
            e.run_script_blocking(&format!("(move-window-to-split {p1} {p0} \"bottom\")"), cx);
            e.publish_point();
            assert_eq!(e.zoomed_pane(), None);
            assert_eq!(e.selected_pane, p1);
            assert!(
                format_window_layout(&e.layout)
                    .contains(&format!("(vsplit 0.50 (leaf {p0}) (leaf {p1}))")),
                "{}",
                format_window_layout(&e.layout)
            );

            // close-tab-group closes a non-active tab group by ID.
            e.run_script_blocking("(tab-group-new)", cx);
            assert_eq!(e.workspace_tabs.len(), 2);
            let g2 = e.workspace_tabs[e.active_workspace_idx].id;
            e.run_script_blocking("(tab-group-previous)", cx);
            e.run_script_blocking(&format!("(close-tab-group {g2})"), cx);
            assert_eq!(e.workspace_tabs.len(), 1);
            assert!(!e.workspace_tabs.iter().any(|w| w.id == g2));

            // API reference documents the new primitives.
            let (_, api_out, api_err) = e
                .script
                .action_handle()
                .eval_sync(r#"(api-reference "buffers" "zoom")"#);
            assert_eq!(api_err, None);
            let api_text = api_out.unwrap_or_default();
            assert!(api_text.contains("window-zoomed?"), "{api_text}");
            assert!(api_text.contains("zoomed-window"), "{api_text}");

            // Built-in Rust commands and primitives resolve via (function-doc ...).
            for sym in [
                "split-window-right",
                "evil-window-vnew",
                "switch-to-buffer",
                "window-zoomed?",
            ] {
                let (_, doc_val, doc_err) = e
                    .script
                    .action_handle()
                    .eval_sync(&format!(r#"(function-doc "{sym}")"#));
                assert_eq!(doc_err, None);
                let doc = doc_val.unwrap_or_default();
                assert!(doc.len() > 2, "expected non-empty doc for {sym}, got {doc}");
            }

            // api-reference-filtered supports primitives_only and limit.
            let (_, filt_val, filt_err) = e
                .script
                .action_handle()
                .eval_sync(r#"(api-reference-filtered "" "window" #t 3)"#);
            assert_eq!(filt_err, None);
            let filt = filt_val.unwrap_or_default();
            assert!(filt.contains("showing 3 of "), "{filt}");
            assert!(!filt.contains("(Scheme library)"), "{filt}");
        });
    }

    #[gpui::test]
    fn buffer_text_tail_lines_slices_end_of_buffer(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, _| {
            open_active(e, "tail.txt", None, "l0\nl1\nl2\nl3\nl4");
            let out = e.mcp_buffer_text(None, None, Some(2), false).unwrap();
            assert!(out.contains("showing lines 3..5"), "{out}");
            assert!(out.ends_with("---\nl3\nl4"), "{out}");

            // Requesting more tail lines than total returns the whole buffer.
            let all = e.mcp_buffer_text(None, None, Some(99), false).unwrap();
            assert!(all.contains("showing lines 0..5"), "{all}");
            assert!(all.ends_with("---\nl0\nl1\nl2\nl3\nl4"), "{all}");
        });
    }

    #[gpui::test]
    fn manage_layout_split_new_buffer_and_manage_buffer_lifecycle(cx: &mut TestAppContext) {
        let ed = setup(cx);
        let dir = std::env::temp_dir().join(format!("macros-mcp-buf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saved_file = dir.join("saved.txt");
        std::fs::write(&saved_file, "initial\n").unwrap();

        ed.update(cx, |e, cx| {
            open_active(e, "base.rs", None, "fn base() {}\n");
            e.switch_to_buffer_in_current_pane("base.rs", true, cx);

            // Split right with a brand-new unnamed buffer (like :vnew).
            let out = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitRight {
                        pane_id: None,
                        ratio: None,
                        buffer: None,
                        new_buffer: true,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active.name, "[No Name]");
            assert_eq!(e.active.buffer.full_text(), "");
            assert!(out.contains("[No Name]"), "{out}");

            // Split below with a brand-new named buffer.
            let out = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitBelow {
                        pane_id: None,
                        ratio: None,
                        buffer: Some("scratch-notes".into()),
                        new_buffer: true,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active.name, "scratch-notes");
            assert!(out.contains("scratch-notes"), "{out}");

            // Reject duplicate name on new_buffer split.
            assert!(
                ask(e, cx, |reply| {
                    McpRequest::ManageLayout(
                        LayoutOp::SplitRight {
                            pane_id: None,
                            ratio: None,
                            buffer: Some("scratch-notes".into()),
                            new_buffer: true,
                            file: None,
                            terminal: false,
                            target: TabGroupTarget::default(),
                        },
                        reply,
                    )
                })
                .is_err()
            );

            // manage_buffer create (background, switch: false) with content + major mode.
            let created = ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Create {
                        name: Some("bg.rs".into()),
                        content: Some("fn bg() {}\n".into()),
                        major_mode: Some("rust".into()),
                        switch: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert!(created.contains("created buffer \"bg.rs\""), "{created}");
            assert_eq!(e.active.name, "scratch-notes");
            let bg_text = e.mcp_buffer_text(Some("bg.rs"), None, None, false).unwrap();
            assert!(bg_text.contains("fn bg() {}"), "{bg_text}");
            assert!(bg_text.contains("rust"), "{bg_text}");

            // manage_buffer switch to bg.rs, then rename it.
            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Switch {
                        buffer: "bg.rs".into(),
                        pane_id: None,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active.name, "bg.rs");

            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Rename {
                        buffer: None,
                        new_name: "renamed.rs".into(),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active.name, "renamed.rs");

            // Saving an unvisited buffer returns an error.
            assert!(
                ask(e, cx, |reply| {
                    McpRequest::ManageBuffer(BufferOp::Save { buffer: None }, reply)
                })
                .is_err()
            );

            // Save the active file-visiting buffer synchronously and report write errors.
            let active_file = saved_file.with_file_name("active_saved.txt");
            open_active(
                e,
                "active_saved.txt",
                Some(active_file.clone()),
                "active sync save\n",
            );
            e.active.modified = true;
            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(BufferOp::Save { buffer: None }, reply)
            })
            .unwrap();
            assert!(!e.active.modified);
            assert_eq!(
                std::fs::read_to_string(&active_file).unwrap(),
                "active sync save\n"
            );
            let _ = std::fs::remove_file(&active_file);

            // Active save failure (missing parent dir) surfaces as Err, not Ok.
            let bad_path = saved_file
                .parent()
                .unwrap()
                .join("definitely_nonexistent_dir_macros_mcp")
                .join("bad.txt");
            open_active(e, "bad.txt", Some(bad_path), "cannot save\n");
            e.active.modified = true;
            assert!(
                ask(e, cx, |reply| {
                    McpRequest::ManageBuffer(BufferOp::Save { buffer: None }, reply)
                })
                .is_err()
            );
            assert!(e.active.modified);

            // Save an inactive file-visiting buffer without changing active focus.
            open_active(
                e,
                "saved.txt",
                Some(saved_file.clone()),
                "updated via mcp\n",
            );
            e.active.modified = true;
            e.switch_to_buffer_in_current_pane("renamed.rs", true, cx);
            assert_eq!(e.active.name, "renamed.rs");

            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Save {
                        buffer: Some("saved.txt".into()),
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active.name, "renamed.rs");
            assert_eq!(
                std::fs::read_to_string(&saved_file).unwrap(),
                "updated via mcp\n"
            );

            // Kill renamed.rs.
            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Kill {
                        buffer: Some("renamed.rs".into()),
                    },
                    reply,
                )
            })
            .unwrap();
            assert!(!e.has_buffer("renamed.rs"));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn manage_layout_and_buffer_target_background_tab_group_without_stealing_focus(
        cx: &mut TestAppContext,
    ) {
        let ed = setup(cx);
        let dir = std::env::temp_dir().join(format!("macros-mcp-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let disk_file = dir.join("from-disk.txt");
        std::fs::write(&disk_file, "loaded in background\n").unwrap();

        let (g1, g2) = ed.update(cx, |e, cx| {
            open_active(e, "group1.rs", None, "fn one() {}\n");
            e.switch_to_buffer_in_current_pane("group1.rs", true, cx);
            let g1 = e.active_tab_group_id().unwrap();

            ask(e, cx, |reply| {
                McpRequest::ManageLayout(LayoutOp::NewTabGroup, reply)
            })
            .unwrap();
            open_active(e, "group2.rs", None, "fn two() { let x = 1; }\n");
            e.switch_to_buffer_in_current_pane("group2.rs", true, cx);
            // Set a non-empty selection and scroll in the active tab group to verify
            // background mutations leave active editing state untouched.
            e.active.selected_range = 3..6;
            e.active.selection_reversed = true;
            e.active.scroll_offset = gpui::px(42.0);
            let g2 = e.active_tab_group_id().unwrap();
            assert_ne!(g1, g2);
            (g1, g2)
        });

        // Split right with a new buffer in inactive tab group g1.
        ed.update(cx, |e, cx| {
            let out = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitRight {
                        pane_id: None,
                        ratio: Some(0.4),
                        buffer: Some("bg-notes".into()),
                        new_buffer: true,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap();

            // Active tab group g2 and its selection/scroll are untouched.
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "group2.rs");
            assert_eq!(e.active.selected_range, 3..6);
            assert!(e.active.selection_reversed);
            assert_eq!(e.active.scroll_offset, gpui::px(42.0));
            assert_eq!(e.layout.leaves().len(), 1);

            // Tab group g1 now has 2 panes showing group1.rs and bg-notes.
            let ws1 = e.workspace_tabs.iter().find(|w| w.id == g1).unwrap();
            assert_eq!(ws1.layout.leaves().len(), 2);
            assert!(ws1.panes.iter().any(|p| p.buffer == "group1.rs"));
            assert!(ws1.panes.iter().any(|p| p.buffer == "bg-notes"));
            assert!(out.contains(&format!("* tab group #{g2}")), "{out}");
            assert!(out.contains("bg-notes"), "{out}");

            // Balance inactive tab group g1 in the background.
            let balanced = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::Balance {
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert!(!balanced.contains("0.40"), "{balanced}");

            // manage_buffer Create (switch: true) in inactive tab group g1 replaces
            // g1's selected pane without switching away from g2.
            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Create {
                        name: Some("bg-created".into()),
                        content: Some("hello bg\n".into()),
                        major_mode: None,
                        switch: true,
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "group2.rs");
            let ws1 = e.workspace_tabs.iter().find(|w| w.id == g1).unwrap();
            assert!(ws1.panes.iter().any(|p| p.buffer == "bg-created"));

            // Split below with an async file open into inactive tab group g1.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitBelow {
                        pane_id: None,
                        ratio: None,
                        buffer: None,
                        new_buffer: false,
                        file: Some(disk_file.to_string_lossy().into_owned()),
                        terminal: false,
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "group2.rs");
        });

        cx.run_until_parked();

        ed.update(cx, |e, cx| {
            // Even after async file I/O completes, active tab group g2 stays focused
            // and the file landed inside tab group g1.
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "group2.rs");
            assert_eq!(e.layout.leaves().len(), 1);
            let ws1 = e.workspace_tabs.iter().find(|w| w.id == g1).unwrap();
            assert_eq!(ws1.layout.leaves().len(), 3);
            assert!(
                ws1.panes.iter().any(|p| p.buffer == "from-disk.txt"),
                "expected from-disk.txt in g1 panes, got {:?}",
                ws1.panes.iter().map(|p| &p.buffer).collect::<Vec<_>>()
            );

            // Unknown tab_group_id returns a clear error.
            let err = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::Balance {
                        target: TabGroupTarget {
                            tab_group_id: Some(9999),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap_err();
            assert!(err.contains("no tab group #9999"), "{err}");
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[gpui::test]
    fn terminal_id_tracks_live_tab_group_and_pane_in_background(cx: &mut TestAppContext) {
        let ed = setup(cx);
        let dir = std::env::temp_dir().join(format!("macros-mcp-term-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env_out = dir.join("term-env.txt");
        let cmd = format!(
            "printf '%s|%s' \"$MACROS_TERM_ID\" \"$MACROS_TAB_GROUP_ID\" > '{}'; sleep 30",
            env_out.display()
        );

        let (g1, g2, tid, term_pane) = ed.update(cx, |e, cx| {
            let g1 = e.active_tab_group_id().unwrap();
            let tid = e.script.next_async_id();
            e.make_terminal(
                crate::script::MakeTerminalArgs {
                    id: tid,
                    name: "*agent-term*".into(),
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), cmd],
                    directory: dir.to_string_lossy().into_owned(),
                    env: crate::process::EnvOverrides::default(),
                },
                cx,
            );
            let term_pane = e.selected_pane;

            // workspace_layout reports term_id for terminal panes.
            let layout = e.mcp_workspace_layout().unwrap();
            assert!(layout.contains(&format!("term_id: {tid}")), "{layout}");

            // Create a second pane in g1 and select it so the terminal pane is NOT
            // g1's selected pane, then switch to a second tab group g2.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitRight {
                        pane_id: Some(term_pane),
                        ratio: None,
                        buffer: Some("side-notes".into()),
                        new_buffer: true,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();

            ask(e, cx, |reply| {
                McpRequest::ManageLayout(LayoutOp::NewTabGroup, reply)
            })
            .unwrap();
            open_active(e, "user-focus.rs", None, "fn focus() {}\n");
            e.switch_to_buffer_in_current_pane("user-focus.rs", true, cx);
            let g2 = e.active_tab_group_id().unwrap();
            assert_ne!(g1, g2);
            (g1, g2, tid, term_pane)
        });

        // Wait briefly for the shell inside the PTY to write its env vars.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !env_out.exists() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let recorded = std::fs::read_to_string(&env_out).unwrap_or_default();
        assert_eq!(recorded, format!("{tid}|{g1}"));

        ed.update(cx, |e, cx| {
            // Split below targeting terminal_id (with NO pane_id or tab_group_id):
            // must resolve live to g1 and split term_pane specifically, while keeping
            // g2 active.
            let out = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitBelow {
                        pane_id: None,
                        ratio: None,
                        buffer: Some("below-agent".into()),
                        new_buffer: true,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget {
                            tab_group_id: None,
                            terminal_id: Some(tid),
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "user-focus.rs");
            let ws1 = e.workspace_tabs.iter().find(|w| w.id == g1).unwrap();
            assert_eq!(ws1.layout.leaves().len(), 3);
            let new_pane = ws1
                .panes
                .iter()
                .find(|p| p.buffer == "below-agent")
                .expect("below-agent pane in g1")
                .id;
            // The new pane must be vertically paired with term_pane, not side-notes.
            assert!(
                out.contains(&format!(
                    "(vsplit 0.50 (leaf {term_pane}) (leaf {new_pane}))"
                )),
                "{out}"
            );

            // Spawning a terminal in a background split stays inside g1 without
            // disturbing g2.
            let terms_before = e.terminals.len();
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitRight {
                        pane_id: None,
                        ratio: None,
                        buffer: None,
                        new_buffer: false,
                        file: None,
                        terminal: true,
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "user-focus.rs");
            assert_eq!(e.terminals.len(), terms_before + 1);
            let ws1 = e.workspace_tabs.iter().find(|w| w.id == g1).unwrap();
            assert_eq!(ws1.layout.leaves().len(), 4);

            // Unattach *agent-term* from g1: terminal_id alone errors, while
            // terminal_id + tab_group_id falls back to tab_group_id.
            ask(e, cx, |reply| {
                McpRequest::ManageBuffer(
                    BufferOp::Switch {
                        buffer: "side-notes".into(),
                        pane_id: Some(term_pane),
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: None,
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert!(
                ask(e, cx, |reply| {
                    McpRequest::ManageLayout(
                        LayoutOp::Balance {
                            target: TabGroupTarget {
                                tab_group_id: None,
                                terminal_id: Some(tid),
                            },
                        },
                        reply,
                    )
                })
                .is_err()
            );
            assert!(
                ask(e, cx, |reply| {
                    McpRequest::ManageLayout(
                        LayoutOp::Balance {
                            target: TabGroupTarget {
                                tab_group_id: Some(g1),
                                terminal_id: Some(tid),
                            },
                        },
                        reply,
                    )
                })
                .is_ok()
            );
            assert_eq!(e.active_tab_group_id(), Some(g2));

            // Re-attach *agent-term* into g2 (simulating moving the terminal to
            // another tab group) and pass stale tab_group_id: g1 + live terminal_id: tid.
            // Live terminal_id must win and target g2!
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitRight {
                        pane_id: None,
                        ratio: None,
                        buffer: Some("*agent-term*".into()),
                        new_buffer: false,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget::default(),
                    },
                    reply,
                )
            })
            .unwrap();
            let g2_panes_before = e.layout.leaves().len();
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SplitBelow {
                        pane_id: None,
                        ratio: None,
                        buffer: Some("followed-move".into()),
                        new_buffer: true,
                        file: None,
                        terminal: false,
                        target: TabGroupTarget {
                            tab_group_id: Some(g1),
                            terminal_id: Some(tid),
                        },
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.layout.leaves().len(), g2_panes_before + 1);
            assert!(e.panes.iter().any(|p| p.buffer == "followed-move"));

            // SwitchTabGroup with terminal_id switches back to g2 from g1 and
            // focuses the terminal's pane.
            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SwitchTabGroup {
                        tab_group_id: Some(g1),
                        terminal_id: None,
                        direction: None,
                        pane_id: None,
                        buffer: None,
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g1));

            ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::SwitchTabGroup {
                        tab_group_id: None,
                        terminal_id: Some(tid),
                        direction: None,
                        pane_id: None,
                        buffer: None,
                    },
                    reply,
                )
            })
            .unwrap();
            assert_eq!(e.active_tab_group_id(), Some(g2));
            assert_eq!(e.active.name, "*agent-term*");

            // Unknown terminal_id returns a clear error.
            let err = ask(e, cx, |reply| {
                McpRequest::ManageLayout(
                    LayoutOp::Balance {
                        target: TabGroupTarget {
                            tab_group_id: None,
                            terminal_id: Some(888_888),
                        },
                    },
                    reply,
                )
            })
            .unwrap_err();
            assert!(err.contains("no terminal with id 888888"), "{err}");

            // Clean up child terminals.
            e.terminals.clear();
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn mcp_reports_theme_decorations_pane_cells_and_transient(cx: &mut TestAppContext) {
        let ed = setup(cx);
        ed.update(cx, |e, cx| {
            // 1. ThemePalette reports active faces and dark/light polarity.
            cx.update_global::<crate::theme::Theme, _>(|t, _| {
                t.set_active_name("macros-dark");
                t.set("background", crate::theme::rgb(0x18181a));
                t.set("plot-ok", crate::theme::rgb(0x8ec07c));
                t.set_font("plot-ok", "Macros Plot");
            });
            let (tx, rx) = std::sync::mpsc::channel();
            e.on_mcp_request(McpRequest::ThemePalette(tx), cx);
            let palette = rx.recv().unwrap().unwrap();
            assert!(palette.contains("theme: macros-dark (dark)"), "{palette}");
            assert!(palette.contains("plot-ok"), "{palette}");
            assert!(palette.contains("font=\"Macros Plot\""), "{palette}");

            // 2. buffer_text with faces + theme annotates undefined faces & decorations.
            open_active(e, "*dash*", None, "Title\nrow 1\nrow 2\n");
            e.active.overlays.faces =
                vec![(0..5, "plot-ok".into()), (6..11, "nonexistent-face".into())];
            e.active.line_faces.insert(0, "plot-ok".into());
            e.active.overlays.scales.insert(0, 1.35);
            e.active.overlays.folds.push(1..3);
            e.active.gutter_dots.insert(1, "plot-ok".into());
            let theme = cx.global::<crate::theme::Theme>();
            let out = e
                .mcp_buffer_text_with_theme(None, None, None, true, Some(theme))
                .unwrap();
            assert!(out.contains("0 5 plot-ok\n"), "{out}");
            assert!(out.contains("6 11 nonexistent-face (undefined)\n"), "{out}");
            assert!(
                out.contains("--- line faces (line face)\n0 plot-ok\n"),
                "{out}"
            );
            assert!(out.contains("fold 1..3"), "{out}");
            assert!(out.contains("scale line 0: 1.35x"), "{out}");
            assert!(out.contains("gutter-dot line 1: plot-ok"), "{out}");

            // 3. workspace_layout reports pane cell geometry when bounds are known.
            e.char_width = px(8.0);
            e.line_height = px(16.0);
            let pid = e.selected_pane;
            e.pane_bounds = vec![(
                pid,
                gpui::Bounds::new(
                    gpui::point(px(0.0), px(0.0)),
                    gpui::size(px(800.0), px(480.0)),
                ),
            )];
            let layout = e.mcp_workspace_layout().unwrap();
            assert!(layout.contains("100x30"), "{layout}");

            // 4. key_state reports an open transient popup.
            e.transient = Some(TransientState {
                title: "Dashboard Menu".into(),
                columns: vec![crate::script::TransientColumn {
                    title: Some("View".into()),
                    rows: vec![crate::script::TransientItem {
                        key: "g".into(),
                        label: "Refresh".into(),
                        command: "refresh".into(),
                    }],
                }],
                sticky: true,
            });
            let ks = e.key_state();
            let tr = ks.transient.as_deref().unwrap_or("");
            assert!(
                tr.contains("Dashboard Menu (sticky)") && tr.contains("[g] Refresh"),
                "{tr}"
            );
        });
    }
}
