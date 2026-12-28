//! Install, inspect, and uninstall the local Macros MCP server entry in the
//! global configuration files of supported AI CLI tools.
//!
//! Every operation preserves unrelated keys, other MCP servers, and (for TOML
//! configs such as Codex) existing comments and formatting. Malformed configs
//! are reported as [`McpClientInstallStatus::ConfigError`] and never silently
//! overwritten.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

/// Server key written under each client's MCP server map.
pub(crate) const MACROS_SERVER_NAME: &str = "macros";

/// Target MCP endpoint parameters for installing or checking a client config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpEndpoint {
    pub url: String,
    /// Effective bearer token, when known (either configured explicitly or
    /// already present on disk). `None` during passive inspection before a
    /// token has ever been generated.
    pub token: Option<String>,
}

impl McpEndpoint {
    pub(crate) fn for_port(port: u16, token: Option<String>) -> Self {
        Self {
            url: crate::mcp::endpoint_url(port),
            token,
        }
    }

    fn bearer_header(&self) -> Option<String> {
        self.token
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(|t| format!("Bearer {t}"))
    }
}

/// Supported external AI CLI tools that can connect to Macros's Streamable HTTP
/// MCP server via their global configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum McpClient {
    ClaudeCode,
    Antigravity,
    Cursor,
    Codex,
    GeminiCli,
    CopilotCli,
    OpenCode,
}

impl McpClient {
    pub(crate) const ALL: &'static [Self] = &[
        Self::ClaudeCode,
        Self::Antigravity,
        Self::Cursor,
        Self::Codex,
        Self::GeminiCli,
        Self::CopilotCli,
        Self::OpenCode,
    ];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::CopilotCli => "copilot-cli",
            Self::OpenCode => "opencode",
        }
    }

    pub(crate) const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Antigravity => "Antigravity",
            Self::Cursor => "Cursor",
            Self::Codex => "Codex",
            Self::GeminiCli => "Gemini CLI",
            Self::CopilotCli => "GitHub Copilot CLI",
            Self::OpenCode => "OpenCode",
        }
    }

    /// CLI executable names searched on `PATH` to show whether the tool is
    /// installed locally.
    pub(crate) const fn cli_binaries(self) -> &'static [&'static str] {
        match self {
            Self::ClaudeCode => &["claude"],
            Self::Antigravity => &["agy", "antigravity", "antigravity-cli"],
            Self::Cursor => &["cursor-agent", "cursor"],
            Self::Codex => &["codex"],
            Self::GeminiCli => &["gemini"],
            Self::CopilotCli => &["copilot"],
            Self::OpenCode => &["opencode"],
        }
    }

    /// Human-friendly tilde-prefixed path shown in the Settings UI.
    pub(crate) const fn display_config_path(self) -> &'static str {
        match self {
            Self::ClaudeCode => "~/.claude.json",
            Self::Antigravity => "~/.gemini/config/mcp_config.json",
            Self::Cursor => "~/.cursor/mcp.json",
            Self::Codex => "~/.codex/config.toml",
            Self::GeminiCli => "~/.gemini/settings.json",
            Self::CopilotCli => "~/.copilot/mcp-config.json",
            Self::OpenCode => "~/.config/opencode/opencode.json",
        }
    }

    /// Path to the client's global config file relative to `home`.
    pub(crate) fn config_path_in(self, home: &Path) -> PathBuf {
        match self {
            Self::ClaudeCode => home.join(".claude.json"),
            Self::Antigravity => home.join(".gemini").join("config").join("mcp_config.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::GeminiCli => home.join(".gemini").join("settings.json"),
            Self::CopilotCli => home.join(".copilot").join("mcp-config.json"),
            Self::OpenCode => home.join(".config").join("opencode").join("opencode.json"),
        }
    }

    /// Resolve the live global config path for this client on the current host.
    pub(crate) fn config_path(self) -> Result<PathBuf, String> {
        if self == Self::Codex
            && let Ok(codex_home) = std::env::var("CODEX_HOME")
            && !codex_home.trim().is_empty()
        {
            return Ok(
                PathBuf::from(crate::util::expand_tilde(codex_home.trim())).join("config.toml")
            );
        }
        let home = crate::runtime::home_dir()
            .ok_or_else(|| "could not determine home directory".to_string())?;
        Ok(self.config_path_in(&home))
    }

    /// Detect the first matching CLI binary for this client on `PATH`.
    pub(crate) fn detect_binary(self) -> Option<PathBuf> {
        self.cli_binaries()
            .iter()
            .find_map(|name| crate::util::executable_find(name))
    }

    /// Inspect this client's live global config against `endpoint`.
    pub(crate) fn inspect(self, endpoint: &McpEndpoint) -> McpClientInstallStatus {
        match self.config_path() {
            Ok(path) => self.inspect_path(&path, endpoint),
            Err(e) => McpClientInstallStatus::ConfigError(e),
        }
    }

    /// Inspect `path` for this client's `macros` MCP entry against `endpoint`.
    pub(crate) fn inspect_path(
        self,
        path: &Path,
        endpoint: &McpEndpoint,
    ) -> McpClientInstallStatus {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return McpClientInstallStatus::NotInstalled;
            }
            Err(e) => return McpClientInstallStatus::ConfigError(e.to_string()),
        };
        if content.trim().is_empty() {
            return McpClientInstallStatus::NotInstalled;
        }
        match self {
            Self::Codex => inspect_codex_toml(&content, endpoint),
            _ => inspect_json_config(self, &content, endpoint),
        }
    }

    /// Install or update the `macros` MCP entry in this client's global config.
    pub(crate) fn install(self, url: &str, token: &str) -> Result<PathBuf, String> {
        let path = self.config_path()?;
        self.install_at(&path, url, token)?;
        Ok(path)
    }

    /// Install or update the `macros` MCP entry at an explicit `path`.
    pub(crate) fn install_at(self, path: &Path, url: &str, token: &str) -> Result<(), String> {
        match self {
            Self::Codex => install_codex_toml(path, url, token),
            _ => install_json_config(self, path, url, token),
        }
    }

    /// Remove the `macros` MCP entry from this client's global config.
    pub(crate) fn uninstall(self) -> Result<PathBuf, String> {
        let path = self.config_path()?;
        self.uninstall_at(&path)?;
        Ok(path)
    }

    /// Remove the `macros` MCP entry from an explicit `path`.
    pub(crate) fn uninstall_at(self, path: &Path) -> Result<(), String> {
        match self {
            Self::Codex => uninstall_codex_toml(path),
            _ => uninstall_json_config(self, path),
        }
    }
}

/// Whether the `macros` MCP entry is installed in a client's global config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpClientInstallStatus {
    NotInstalled,
    Installed,
    /// Installed, but URL or Bearer token differs from Macros's active config.
    Outdated,
    /// Existing config file could not be read or parsed; never overwritten.
    ConfigError(String),
}

impl McpClientInstallStatus {
    pub(crate) fn is_installed(&self) -> bool {
        matches!(self, Self::Installed | Self::Outdated)
    }
}

/// Snapshot of one AI CLI client's PATH availability and global MCP status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpClientState {
    pub client: McpClient,
    pub binary_path: Option<PathBuf>,
    pub config_display: String,
    pub status: McpClientInstallStatus,
}

/// Scan all supported AI CLI tools for binary presence on `PATH` and inspect
/// each tool's global MCP configuration. Safe to run on a background thread.
pub(crate) fn scan_all_clients(endpoint: &McpEndpoint) -> Vec<McpClientState> {
    McpClient::ALL
        .iter()
        .map(|&client| {
            let binary_path = client.detect_binary();
            let config_display = display_path_for(client);
            let status = client.inspect(endpoint);
            McpClientState {
                client,
                binary_path,
                config_display,
                status,
            }
        })
        .collect()
}

/// Refresh only the config-file statuses of an existing snapshot (preserving
/// cached `PATH` binary detections so interactive toggles are instant).
pub(crate) fn refresh_client_statuses(states: &mut Vec<McpClientState>, endpoint: &McpEndpoint) {
    if states.is_empty() {
        *states = McpClient::ALL
            .iter()
            .map(|&client| McpClientState {
                client,
                binary_path: None,
                config_display: display_path_for(client),
                status: client.inspect(endpoint),
            })
            .collect();
        return;
    }
    for state in states.iter_mut() {
        state.config_display = display_path_for(state.client);
        state.status = state.client.inspect(endpoint);
    }
}

fn display_path_for(client: McpClient) -> String {
    if client == McpClient::Codex
        && let Ok(codex_home) = std::env::var("CODEX_HOME")
        && !codex_home.trim().is_empty()
    {
        return format!(
            "{}/config.toml",
            codex_home.trim().trim_end_matches(['/', '\\'])
        );
    }
    client.display_config_path().to_string()
}

// --- JSON client configs -----------------------------------------------------

fn build_json_entry(client: McpClient, url: &str, token: &str) -> Value {
    let auth = format!("Bearer {token}");
    match client {
        McpClient::ClaudeCode => json!({
            "type": "http",
            "url": url,
            "headers": {
                "Authorization": auth,
            }
        }),
        McpClient::Antigravity | McpClient::Cursor => json!({
            "url": url,
            "headers": {
                "Authorization": auth,
            }
        }),
        McpClient::GeminiCli => json!({
            "httpUrl": url,
            "headers": {
                "Authorization": auth,
            }
        }),
        McpClient::CopilotCli => json!({
            "type": "http",
            "url": url,
            "headers": {
                "Authorization": auth,
            },
            "tools": ["*"],
        }),
        McpClient::OpenCode => json!({
            "type": "remote",
            "url": url,
            "enabled": true,
            "oauth": false,
            "headers": {
                "Authorization": auth,
            }
        }),
        McpClient::Codex => unreachable!("Codex uses TOML config"),
    }
}

fn json_entry_url(client: McpClient, entry: &Value) -> Option<&str> {
    let obj = entry.as_object()?;
    match client {
        McpClient::GeminiCli => obj.get("httpUrl").and_then(Value::as_str),
        McpClient::Antigravity => obj
            .get("url")
            .or_else(|| obj.get("serverUrl"))
            .and_then(Value::as_str),
        _ => obj.get("url").and_then(Value::as_str),
    }
}

fn json_entry_auth(entry: &Value) -> Option<&str> {
    let headers = entry.as_object()?.get("headers")?.as_object()?;
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| v.as_str())
}

fn lookup_json_entry(client: McpClient, root: &Map<String, Value>) -> Option<&Value> {
    match client {
        McpClient::OpenCode => {
            let mcp = root.get("mcp")?.as_object()?;
            mcp.get("servers")
                .and_then(Value::as_object)
                .and_then(|s| s.get(MACROS_SERVER_NAME))
                .or_else(|| mcp.get(MACROS_SERVER_NAME))
        }
        _ => root.get("mcpServers")?.as_object()?.get(MACROS_SERVER_NAME),
    }
}

fn inspect_json_config(
    client: McpClient,
    content: &str,
    endpoint: &McpEndpoint,
) -> McpClientInstallStatus {
    let parsed: Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(e) => return McpClientInstallStatus::ConfigError(format!("Invalid JSON: {e}")),
    };
    let Some(root) = parsed.as_object() else {
        return McpClientInstallStatus::ConfigError("Config root is not a JSON object".into());
    };
    let Some(entry) = lookup_json_entry(client, root) else {
        return McpClientInstallStatus::NotInstalled;
    };
    compare_entry_with_endpoint(
        json_entry_url(client, entry),
        json_entry_auth(entry),
        endpoint,
    )
}

fn compare_entry_with_endpoint(
    found_url: Option<&str>,
    found_auth: Option<&str>,
    endpoint: &McpEndpoint,
) -> McpClientInstallStatus {
    let url_matches = found_url == Some(endpoint.url.as_str());
    let auth_matches = match endpoint.bearer_header() {
        Some(expected) => found_auth == Some(expected.as_str()),
        None => false,
    };
    if url_matches && auth_matches {
        McpClientInstallStatus::Installed
    } else {
        McpClientInstallStatus::Outdated
    }
}

fn read_or_empty_json_object(path: &Path) -> Result<(Map<String, Value>, bool), String> {
    match std::fs::read_to_string(path) {
        Ok(content) if content.trim().is_empty() => Ok((Map::new(), true)),
        Ok(content) => {
            let parsed: Value = serde_json::from_str(&content)
                .map_err(|e| format!("{}: invalid JSON ({e})", path.display()))?;
            let root = parsed
                .as_object()
                .cloned()
                .ok_or_else(|| format!("{}: root value is not a JSON object", path.display()))?;
            Ok((root, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((Map::new(), false)),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// OpenCode 1.x stores entries directly under `mcp.<name>`, whereas OpenCode
/// 2.x uses `mcp.servers.<name>`. Follow whichever convention an existing
/// `opencode.json` already uses, defaulting to `mcp.servers` for fresh files.
fn opencode_uses_legacy_flat_mcp(mcp_obj: &Map<String, Value>) -> bool {
    if mcp_obj.get("servers").is_some_and(Value::is_object) {
        return false;
    }
    mcp_obj.values().any(|v| {
        v.as_object().is_some_and(|o| {
            o.contains_key("type") || o.contains_key("url") || o.contains_key("command")
        })
    })
}

fn install_json_config(
    client: McpClient,
    path: &Path,
    url: &str,
    token: &str,
) -> Result<(), String> {
    let (mut root, existed) = read_or_empty_json_object(path)?;
    let entry = build_json_entry(client, url, token);

    match client {
        McpClient::OpenCode => {
            let mcp_val = root
                .entry("mcp".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(mcp_obj) = mcp_val.as_object_mut() else {
                return Err(format!(
                    "{}: expected \"mcp\" to be a JSON object",
                    path.display()
                ));
            };
            if opencode_uses_legacy_flat_mcp(mcp_obj) {
                mcp_obj.insert(MACROS_SERVER_NAME.to_string(), entry);
            } else {
                mcp_obj.remove(MACROS_SERVER_NAME);
                let servers_val = mcp_obj
                    .entry("servers".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(servers_obj) = servers_val.as_object_mut() else {
                    return Err(format!(
                        "{}: expected \"mcp.servers\" to be a JSON object",
                        path.display()
                    ));
                };
                servers_obj.insert(MACROS_SERVER_NAME.to_string(), entry);
            }
        }
        _ => {
            let servers_val = root
                .entry("mcpServers".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(servers_obj) = servers_val.as_object_mut() else {
                return Err(format!(
                    "{}: expected \"mcpServers\" to be a JSON object",
                    path.display()
                ));
            };
            servers_obj.insert(MACROS_SERVER_NAME.to_string(), entry);
        }
    }

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("failed to serialize JSON: {e}"))?;
    rendered.push('\n');
    write_config_file(path, rendered.as_bytes(), !existed)
}

fn uninstall_json_config(client: McpClient, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let (mut root, _) = read_or_empty_json_object(path)?;
    let mut changed = false;

    match client {
        McpClient::OpenCode => {
            if let Some(mcp_obj) = root.get_mut("mcp").and_then(Value::as_object_mut) {
                if let Some(servers_obj) = mcp_obj.get_mut("servers").and_then(Value::as_object_mut)
                {
                    changed |= servers_obj.remove(MACROS_SERVER_NAME).is_some();
                }
                changed |= mcp_obj.remove(MACROS_SERVER_NAME).is_some();
            }
        }
        _ => {
            if let Some(servers_obj) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
                changed |= servers_obj.remove(MACROS_SERVER_NAME).is_some();
            }
        }
    }

    if !changed {
        return Ok(());
    }
    let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("failed to serialize JSON: {e}"))?;
    rendered.push('\n');
    write_config_file(path, rendered.as_bytes(), false)
}

// --- Codex TOML config (`~/.codex/config.toml`) ------------------------------

enum TomlHeader {
    Table(Vec<String>),
    ArrayTable,
}

/// Classify a TOML section header line (`[foo.bar]` or `[[foo]]`).
fn parse_toml_header(line: &str) -> Option<TomlHeader> {
    let trimmed = strip_toml_comment(line).trim();
    if trimmed.starts_with("[[") && trimmed.ends_with("]]") && trimmed.len() > 4 {
        return Some(TomlHeader::ArrayTable);
    }
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in inner.chars() {
        if let Some(q) = quote {
            if q == '"' && escape {
                cur.push(ch);
                escape = false;
            } else if q == '"' && ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else {
            match ch {
                '"' | '\'' => quote = Some(ch),
                '.' => {
                    parts.push(cur.trim().to_string());
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    parts.push(cur.trim().to_string());
    if parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(TomlHeader::Table(parts))
}

/// Strip a trailing `# ...` TOML comment outside quoted strings.
fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in line.char_indices() {
        if let Some(q) = quote {
            if q == '"' && escape {
                escape = false;
            } else if q == '"' && ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
        } else {
            match ch {
                '"' | '\'' => quote = Some(ch),
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn is_codex_macros_table(parts: &[String]) -> bool {
    parts.len() >= 2 && parts[0] == "mcp_servers" && parts[1] == MACROS_SERVER_NAME
}

fn is_codex_macros_root(parts: &[String]) -> bool {
    parts.len() == 2 && parts[0] == "mcp_servers" && parts[1] == MACROS_SERVER_NAME
}

fn is_codex_macros_headers(parts: &[String]) -> bool {
    parts.len() == 3
        && parts[0] == "mcp_servers"
        && parts[1] == MACROS_SERVER_NAME
        && parts[2] == "http_headers"
}

fn parse_toml_string_literal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        return Some(inner.to_string());
    }
    let inner = trimmed.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn parse_toml_kv(line: &str) -> Option<(String, &str)> {
    let active = strip_toml_comment(line).trim();
    if active.is_empty() || active.starts_with('[') {
        return None;
    }
    let (lhs, rhs) = active.split_once('=')?;
    let key_raw = lhs.trim();
    let key = parse_toml_string_literal(key_raw).unwrap_or_else(|| key_raw.to_string());
    Some((key, rhs.trim()))
}

/// Extract an `Authorization` value from an inline TOML table such as
/// `{ Authorization = "Bearer ...", "X-Foo" = "bar" }`.
fn extract_inline_table_auth(rhs: &str) -> Option<String> {
    let inner = rhs.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut start = 0;
    let mut entries = Vec::new();
    for (idx, ch) in inner.char_indices() {
        if let Some(q) = quote {
            if q == '"' && escape {
                escape = false;
            } else if q == '"' && ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
        } else {
            match ch {
                '"' | '\'' => quote = Some(ch),
                ',' => {
                    entries.push(&inner[start..idx]);
                    start = idx + 1;
                }
                _ => {}
            }
        }
    }
    entries.push(&inner[start..]);
    for entry in entries {
        if let Some((k, v)) = parse_toml_kv(entry)
            && k.eq_ignore_ascii_case("authorization")
        {
            return parse_toml_string_literal(v);
        }
    }
    None
}

fn inspect_codex_toml(content: &str, endpoint: &McpEndpoint) -> McpClientInstallStatus {
    let mut current: Option<Vec<String>> = None;
    let mut saw_macros = false;
    let mut found_url: Option<String> = None;
    let mut found_auth: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(header) = parse_toml_header(line) {
            match header {
                TomlHeader::Table(parts) => {
                    if is_codex_macros_table(&parts) {
                        saw_macros = true;
                    }
                    current = Some(parts);
                }
                TomlHeader::ArrayTable => {
                    current = None;
                }
            }
            continue;
        }
        let Some(parts) = current.as_deref() else {
            continue;
        };
        if is_codex_macros_root(parts) {
            if let Some((key, rhs)) = parse_toml_kv(line) {
                if key == "url" {
                    found_url = parse_toml_string_literal(rhs);
                } else if key == "http_headers" {
                    found_auth = extract_inline_table_auth(rhs);
                }
            }
        } else if is_codex_macros_headers(parts)
            && let Some((key, rhs)) = parse_toml_kv(line)
            && key.eq_ignore_ascii_case("authorization")
        {
            found_auth = parse_toml_string_literal(rhs);
        }
    }

    if !saw_macros {
        return McpClientInstallStatus::NotInstalled;
    }
    compare_entry_with_endpoint(found_url.as_deref(), found_auth.as_deref(), endpoint)
}

fn strip_codex_macros_sections(content: &str) -> (String, bool) {
    let mut kept: Vec<&str> = Vec::new();
    let mut skipping = false;
    let mut removed = false;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(header) = parse_toml_header(line) {
            match header {
                TomlHeader::Table(parts) if is_codex_macros_table(&parts) => {
                    skipping = true;
                    removed = true;
                    continue;
                }
                TomlHeader::Table(_) | TomlHeader::ArrayTable => {
                    skipping = false;
                    kept.push(line);
                    continue;
                }
            }
        }
        if skipping {
            continue;
        }
        kept.push(line);
    }

    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    let out = if kept.is_empty() {
        String::new()
    } else {
        let mut s = kept.join("\n");
        s.push('\n');
        s
    };
    (out, removed)
}

fn escape_toml_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn render_codex_macros_block(url: &str, token: &str) -> String {
    let url_esc = escape_toml_basic_string(url);
    let auth_esc = escape_toml_basic_string(&format!("Bearer {token}"));
    format!(
        "[mcp_servers.{MACROS_SERVER_NAME}]\nurl = \"{url_esc}\"\n\n[mcp_servers.{MACROS_SERVER_NAME}.http_headers]\nAuthorization = \"{auth_esc}\"\n"
    )
}

fn install_codex_toml(path: &Path, url: &str, token: &str) -> Result<(), String> {
    let (existing, existed) = match std::fs::read_to_string(path) {
        Ok(c) => (c, true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), false),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let (mut base, _) = strip_codex_macros_sections(&existing);
    if !base.is_empty() {
        base.push('\n');
    }
    base.push_str(&render_codex_macros_block(url, token));
    write_config_file(path, base.as_bytes(), !existed)
}

fn uninstall_codex_toml(path: &Path) -> Result<(), String> {
    let existing = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let (cleaned, removed) = strip_codex_macros_sections(&existing);
    if !removed {
        return Ok(());
    }
    write_config_file(path, cleaned.as_bytes(), false)
}

// --- Atomic file write helper ------------------------------------------------

fn write_config_file(path: &Path, bytes: &[u8], newly_created: bool) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    crate::save::atomic_write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if newly_created {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "macros-mcp-clients-{name}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trip_install_inspect_outdated_and_uninstall_for_all_clients() {
        let dir = temp_dir("all-clients");
        let ep1 = McpEndpoint::for_port(7811, Some("tok-1".into()));
        let ep2 = McpEndpoint::for_port(7822, Some("tok-1".into()));
        let ep3 = McpEndpoint::for_port(7811, Some("tok-2".into()));

        for &client in McpClient::ALL {
            let path = client.config_path_in(&dir);

            // Missing config => NotInstalled, uninstall is a no-op.
            assert_eq!(
                client.inspect_path(&path, &ep1),
                McpClientInstallStatus::NotInstalled,
                "{client:?}"
            );
            client.uninstall_at(&path).unwrap();
            assert!(
                !path.exists(),
                "{client:?} uninstall should not create file"
            );

            // Install => Installed.
            client
                .install_at(&path, &ep1.url, ep1.token.as_deref().unwrap())
                .unwrap();
            assert_eq!(
                client.inspect_path(&path, &ep1),
                McpClientInstallStatus::Installed,
                "{client:?}"
            );

            // Port or token change => Outdated.
            assert_eq!(
                client.inspect_path(&path, &ep2),
                McpClientInstallStatus::Outdated,
                "{client:?} port change"
            );
            assert_eq!(
                client.inspect_path(&path, &ep3),
                McpClientInstallStatus::Outdated,
                "{client:?} token change"
            );

            // Re-installing updates to the new endpoint cleanly.
            client
                .install_at(&path, &ep2.url, ep2.token.as_deref().unwrap())
                .unwrap();
            assert_eq!(
                client.inspect_path(&path, &ep2),
                McpClientInstallStatus::Installed,
                "{client:?} updated"
            );

            // Uninstall => NotInstalled.
            client.uninstall_at(&path).unwrap();
            assert_eq!(
                client.inspect_path(&path, &ep2),
                McpClientInstallStatus::NotInstalled,
                "{client:?} after uninstall"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_install_and_uninstall_preserve_unrelated_keys_and_servers() {
        let dir = temp_dir("json-preserve");
        let path = McpClient::ClaudeCode.config_path_in(&dir);
        std::fs::write(
            &path,
            r#"{
  "numStartups": 42,
  "mcpServers": {
    "other": {
      "command": "npx",
      "args": ["-y", "other-server"]
    }
  }
}
"#,
        )
        .unwrap();

        let ep = McpEndpoint::for_port(7811, Some("secret".into()));
        McpClient::ClaudeCode
            .install_at(&path, &ep.url, "secret")
            .unwrap();
        let after_install: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after_install["numStartups"], 42);
        assert_eq!(after_install["mcpServers"]["other"]["command"], "npx");
        assert_eq!(after_install["mcpServers"]["macros"]["type"], "http");
        assert_eq!(
            after_install["mcpServers"]["macros"]["url"],
            "http://127.0.0.1:7811/mcp"
        );
        assert_eq!(
            after_install["mcpServers"]["macros"]["headers"]["Authorization"],
            "Bearer secret"
        );

        McpClient::ClaudeCode.uninstall_at(&path).unwrap();
        let after_uninstall: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after_uninstall["numStartups"], 42);
        assert_eq!(after_uninstall["mcpServers"]["other"]["command"], "npx");
        assert!(after_uninstall["mcpServers"].get("macros").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gemini_cli_uses_http_url_field() {
        let dir = temp_dir("gemini-http-url");
        let path = McpClient::GeminiCli.config_path_in(&dir);
        McpClient::GeminiCli
            .install_at(&path, "http://127.0.0.1:7811/mcp", "tok")
            .unwrap();
        let val: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            val["mcpServers"]["macros"]["httpUrl"],
            "http://127.0.0.1:7811/mcp"
        );
        assert!(val["mcpServers"]["macros"].get("url").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_supports_both_v2_nested_and_v1_flat_mcp_schemas() {
        let dir = temp_dir("opencode-schemas");
        let path = McpClient::OpenCode.config_path_in(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Legacy v1 flat `mcp.<name>` file stays flat on install and removes cleanly.
        std::fs::write(
            &path,
            r#"{
  "mcp": {
    "existing": {
      "type": "remote",
      "url": "https://example.com/mcp"
    }
  }
}
"#,
        )
        .unwrap();
        let ep = McpEndpoint::for_port(7811, Some("tok".into()));
        McpClient::OpenCode
            .install_at(&path, &ep.url, "tok")
            .unwrap();
        let val: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(val["mcp"]["macros"]["type"], "remote");
        assert_eq!(val["mcp"]["macros"]["oauth"], false);
        assert_eq!(
            McpClient::OpenCode.inspect_path(&path, &ep),
            McpClientInstallStatus::Installed
        );
        McpClient::OpenCode.uninstall_at(&path).unwrap();
        let val2: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(val2["mcp"].get("macros").is_none());
        assert!(val2["mcp"].get("existing").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_toml_preserves_comments_other_tables_and_handles_inline_headers() {
        let dir = temp_dir("codex-toml");
        let path = McpClient::Codex.config_path_in(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# User codex settings\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\nurl = \"https://other.example/mcp\"\n",
        )
        .unwrap();

        let ep = McpEndpoint::for_port(7811, Some("codex-tok".into()));
        McpClient::Codex
            .install_at(&path, &ep.url, "codex-tok")
            .unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# User codex settings"));
        assert!(written.contains("[mcp_servers.other]"));
        assert!(written.contains("[mcp_servers.macros]"));
        assert!(written.contains("Authorization = \"Bearer codex-tok\""));
        assert_eq!(
            McpClient::Codex.inspect_path(&path, &ep),
            McpClientInstallStatus::Installed
        );

        // Uninstall restores the rest verbatim.
        McpClient::Codex.uninstall_at(&path).unwrap();
        let cleaned = std::fs::read_to_string(&path).unwrap();
        assert!(cleaned.contains("# User codex settings"));
        assert!(cleaned.contains("[mcp_servers.other]"));
        assert!(!cleaned.contains("mcp_servers.macros"));
        assert_eq!(
            McpClient::Codex.inspect_path(&path, &ep),
            McpClientInstallStatus::NotInstalled
        );

        // Inline http_headers + quoted table key are also recognized on inspect.
        std::fs::write(
            &path,
            "[mcp_servers.\"macros\"]\r\nurl = \"http://127.0.0.1:7811/mcp\"\r\nhttp_headers = { Authorization = \"Bearer codex-tok\" }\r\n",
        )
        .unwrap();
        assert_eq!(
            McpClient::Codex.inspect_path(&path, &ep),
            McpClientInstallStatus::Installed
        );

        // Array-of-tables `[[...]]` after `[mcp_servers.macros]` is preserved on uninstall.
        std::fs::write(
            &path,
            "[mcp_servers.macros]\nurl = \"http://127.0.0.1:7811/mcp\"\n\n[mcp_servers.macros.http_headers]\nAuthorization = \"Bearer codex-tok\"\n\n[[projects]]\npath = \"/tmp/work\"\n",
        )
        .unwrap();
        McpClient::Codex.uninstall_at(&path).unwrap();
        let after_array = std::fs::read_to_string(&path).unwrap();
        assert!(after_array.contains("[[projects]]"));
        assert!(after_array.contains("path = \"/tmp/work\""));
        assert!(!after_array.contains("mcp_servers.macros"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_json_config_reports_error_and_is_not_overwritten() {
        let dir = temp_dir("malformed-json");
        let path = McpClient::Antigravity.config_path_in(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let broken = "{ not valid json";
        std::fs::write(&path, broken).unwrap();

        let ep = McpEndpoint::for_port(7811, Some("tok".into()));
        assert!(matches!(
            McpClient::Antigravity.inspect_path(&path, &ep),
            McpClientInstallStatus::ConfigError(_)
        ));
        assert!(
            McpClient::Antigravity
                .install_at(&path, &ep.url, "tok")
                .is_err()
        );
        assert!(McpClient::Antigravity.uninstall_at(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
