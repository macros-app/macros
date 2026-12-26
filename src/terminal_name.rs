//! Dynamic, human-readable naming for embedded and remote terminal buffers.
//!
//! Replaces generic `*terminal*<N>` names with names reflecting the active AI
//! coding agent (`Claude · Fix terminal naming`, `Antigravity · Rename terminals`),
//! interactive shell + running/last command (`zsh · cargo test`, `bash · git status`,
//! `zsh`), or directly launched CLI program (`nvim · src/terminal.rs`, `htop`).

use std::path::Path;

/// Visual separator between the primary program/agent name and its command or
/// session title. Avoids `:` so local names never clash with multiplexer
/// `host:<buffer>` prefixes.
pub const NAME_SEP: &str = " · ";

/// Maximum number of characters kept in the detail segment after [`NAME_SEP`].
const MAX_DETAIL_CHARS: usize = 36;

/// Snapshot of a terminal's live metadata used to derive its buffer name.
#[derive(Debug, Default)]
pub struct TerminalNameInput<'a> {
    /// Executable that spawned the PTY (e.g. `"/bin/zsh"`, `"htop"`, `"claude"`).
    pub launched_executable: &'a str,
    /// Arguments passed to an explicit `M-x term-run` program (empty for login shells).
    pub launched_args: &'a [String],
    /// `true` when the terminal runs an interactive shell rather than a direct program.
    pub is_shell_launch: bool,
    /// Leading argv tokens of the PTY's live foreground process (Unix).
    pub foreground_args: &'a [String],
    /// Live OSC 0/2 window title emitted by the running program.
    pub title: &'a str,
    /// Most recent command executed in the shell (from OSC 633;E / OSC 133;C or fg poll).
    pub last_command: Option<&'a str>,
    /// `true` while a shell command is actively executing (between OSC 133;C and 133;D/A).
    pub command_running: bool,
    /// Live working directory (OSC 7 or launch directory).
    pub cwd: Option<&'a Path>,
}

/// Known AI coding agents rendered with capitalized product names and live
/// session titles (`Claude · Fix terminal naming`, `Antigravity · macros`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiAgent {
    Claude,
    Antigravity,
    Cursor,
    Codex,
    Gemini,
    Copilot,
    Aider,
    OpenCode,
}

impl AiAgent {
    const fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Antigravity => "Antigravity",
            Self::Cursor => "Cursor",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
            Self::Copilot => "Copilot",
            Self::Aider => "Aider",
            Self::OpenCode => "OpenCode",
        }
    }

    const fn canonical_cli(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "agy",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Copilot => "copilot",
            Self::Aider => "aider",
            Self::OpenCode => "opencode",
        }
    }

    /// Brand names/prefixes to strip from OSC titles so boilerplate like
    /// `"✳ Claude Code"` or `"Antigravity — macros"` doesn't duplicate the
    /// agent's display name.
    const fn title_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["claude code", "claude"],
            Self::Antigravity => &["antigravity cli", "antigravity", "agy"],
            Self::Cursor => &["cursor agent", "cursor cli", "cursor"],
            Self::Codex => &["openai codex", "codex cli", "codex"],
            Self::Gemini => &["gemini cli", "gemini"],
            Self::Copilot => &["github copilot", "copilot"],
            Self::Aider => &["aider chat", "aider"],
            Self::OpenCode => &["opencode"],
        }
    }
}

/// Normalize an executable path or token into its clean lowercase stem
/// (stripping directories, login-shell leading `-`, quotes, and script/Windows extensions).
pub fn normalize_executable_stem(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let base = base.trim_start_matches('-');
    let lower = base.to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".mjs", ".cjs", ".js", ".py", ".sh"] {
        if let Some(stripped) = lower.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped.to_string();
        }
    }
    lower
}

/// Returns `true` when `token` names a recognized interactive shell.
pub fn is_shell_executable(token: &str) -> bool {
    matches!(
        normalize_executable_stem(token).as_str(),
        "zsh"
            | "bash"
            | "fish"
            | "sh"
            | "dash"
            | "ash"
            | "ksh"
            | "tcsh"
            | "csh"
            | "nu"
            | "pwsh"
            | "powershell"
    )
}

fn is_session_wrapper(token: &str) -> bool {
    matches!(
        normalize_executable_stem(token).as_str(),
        "ssh" | "mosh" | "mosh-client" | "tmux" | "screen" | "zellij"
    )
}

fn is_runtime_launcher(stem: &str) -> bool {
    matches!(
        stem,
        "node"
            | "nodejs"
            | "bun"
            | "bunx"
            | "deno"
            | "npx"
            | "pnpx"
            | "npm"
            | "pnpm"
            | "yarn"
            | "python"
            | "python3"
            | "uv"
            | "uvx"
            | "ruby"
            | "bundle"
            | "env"
            | "sudo"
            | "doas"
            | "time"
            | "caffeinate"
            | "rlwrap"
            | "exec"
    )
}

fn agent_from_token(raw: &str) -> Option<AiAgent> {
    let stem = normalize_executable_stem(raw);
    let lower_full = raw.to_ascii_lowercase();

    if lower_full.contains("claude-code") || lower_full.contains("@anthropic") {
        return Some(AiAgent::Claude);
    }
    if lower_full.contains("antigravity") {
        return Some(AiAgent::Antigravity);
    }
    if lower_full.contains("@openai/codex") || lower_full.contains("openai-codex") {
        return Some(AiAgent::Codex);
    }
    if lower_full.contains("cursor-agent") || lower_full.contains("cursor.app") {
        return Some(AiAgent::Cursor);
    }

    match stem.as_str() {
        "claude" | "claude-code" => Some(AiAgent::Claude),
        "agy" | "antigravity" | "antigravity-cli" => Some(AiAgent::Antigravity),
        "codex" | "codex-cli" => Some(AiAgent::Codex),
        "cursor" | "cursor-agent" | "cursor-cli" => Some(AiAgent::Cursor),
        "gemini" | "gemini-cli" => Some(AiAgent::Gemini),
        "copilot" | "github-copilot-cli" => Some(AiAgent::Copilot),
        "aider" | "aider-chat" => Some(AiAgent::Aider),
        "opencode" => Some(AiAgent::OpenCode),
        _ => None,
    }
}

/// Detect an AI agent from process `argv` tokens, returning the agent and the
/// index in `args` of the token that identified it (so trailing CLI flags can
/// be extracted cleanly).
fn agent_from_args(args: &[String]) -> Option<(AiAgent, usize)> {
    let first = args.first()?;
    let stem = normalize_executable_stem(first);

    if stem == "gh"
        && args
            .get(1)
            .is_some_and(|a| a.eq_ignore_ascii_case("copilot"))
    {
        return Some((AiAgent::Copilot, 1));
    }

    if let Some(agent) = agent_from_token(first) {
        return Some((agent, 0));
    }

    if is_runtime_launcher(&stem) {
        for (idx, arg) in args.iter().enumerate().skip(1) {
            if arg.starts_with('-') || arg.contains('=') {
                continue;
            }
            if let Some(agent) = agent_from_token(arg) {
                return Some((agent, idx));
            }
            let lower = arg.to_ascii_lowercase();
            if !matches!(lower.as_str(), "run" | "exec" | "dlx" | "x" | "tool") {
                break;
            }
        }
    }

    None
}

fn agent_from_title(raw_title: &str) -> Option<AiAgent> {
    let title = raw_title.trim();
    if title.is_empty() {
        return None;
    }
    let lower = title.to_ascii_lowercase();
    if lower.contains("claude code") {
        return Some(AiAgent::Claude);
    }
    if lower.contains("antigravity") {
        return Some(AiAgent::Antigravity);
    }
    if lower.contains("openai codex") || lower.contains("codex cli") {
        return Some(AiAgent::Codex);
    }
    if lower.contains("cursor agent") || lower.contains("cursor cli") {
        return Some(AiAgent::Cursor);
    }
    if lower.contains("github copilot") {
        return Some(AiAgent::Copilot);
    }
    if lower.contains("gemini cli") {
        return Some(AiAgent::Gemini);
    }

    let cleaned = strip_leading_status_glyphs(title);
    let first_word = cleaned.split_whitespace().next().unwrap_or("");
    if first_word.is_empty()
        || (first_word.contains(':') && !first_word.starts_with('/'))
        || first_word.starts_with('~')
        || (first_word.starts_with('/') && !first_word.contains("/bin/"))
    {
        return None;
    }
    agent_from_token(first_word)
}

/// Strip leading spinner/status symbols (e.g. `✳ `, `⠂ `, `● `, `⠋ `) while
/// leaving alphanumeric characters and paths intact.
fn strip_leading_status_glyphs(s: &str) -> &str {
    s.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '/' && c != '~')
}

/// Returns `true` when `s` looks like a generic shell prompt title
/// (`user@host: ~/dir` or a bare path `~/repos/macros` / `/Users/...`).
fn looks_like_shell_prompt_title(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with('~') || trimmed.starts_with('/') {
        return true;
    }
    if let Some((left, _)) = trimmed.split_once(':')
        && left.contains('@')
        && !left.contains(char::is_whitespace)
    {
        return true;
    }
    false
}

/// Extract a clean task/session subtitle from an AI agent's OSC window title.
fn clean_agent_osc_title(agent: AiAgent, raw_title: &str) -> Option<String> {
    let collapsed = collapse_whitespace(raw_title);
    let cleaned = strip_leading_status_glyphs(&collapsed).trim();
    if cleaned.is_empty() || looks_like_shell_prompt_title(cleaned) {
        return None;
    }

    let mut candidate = cleaned.to_string();
    let lower = candidate.to_ascii_lowercase();

    // Strip leading brand prefix (e.g. "Claude Code — Fix tests" or "Antigravity — macros").
    for &prefix in agent.title_prefixes() {
        if lower == prefix {
            return None;
        }
        if let Some(rest) = strip_ascii_prefix_ci(&candidate, prefix) {
            let trimmed = trim_title_separators(rest);
            if trimmed.is_empty() {
                return None;
            }
            // Only treat as a brand prefix if separated by whitespace or punctuation.
            if rest.len() != trimmed.len() {
                candidate = trimmed.to_string();
                break;
            }
        }
    }

    // Strip trailing brand suffix (e.g. "Fix tests — Claude Code").
    for &suffix in agent.title_prefixes() {
        if let Some(head) = strip_ascii_suffix_ci(&candidate, suffix) {
            let trimmed = trim_title_separators_end(head);
            if !trimmed.is_empty() && head.len() != trimmed.len() {
                candidate = trimmed.to_string();
                break;
            }
        }
    }

    let final_clean = candidate.trim();
    if final_clean.is_empty() || looks_like_shell_prompt_title(final_clean) {
        return None;
    }
    if agent
        .title_prefixes()
        .iter()
        .any(|p| final_clean.eq_ignore_ascii_case(p))
    {
        return None;
    }
    Some(final_clean.to_string())
}

fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix_len = prefix.len();
    if s.len() < prefix_len || !s.is_char_boundary(prefix_len) {
        return None;
    }
    if s[..prefix_len].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix_len..])
    } else {
        None
    }
}

fn strip_ascii_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let suffix_len = suffix.len();
    if s.len() < suffix_len {
        return None;
    }
    let split = s.len() - suffix_len;
    if !s.is_char_boundary(split) {
        return None;
    }
    if s[split..].eq_ignore_ascii_case(suffix) {
        Some(&s[..split])
    } else {
        None
    }
}

fn is_title_sep_char(c: char) -> bool {
    c.is_whitespace() || matches!(c, '—' | '–' | '-' | ':' | '|' | '·' | '•' | '/')
}

fn trim_title_separators(s: &str) -> &str {
    s.trim_start_matches(is_title_sep_char)
}

fn trim_title_separators_end(s: &str) -> &str {
    s.trim_end_matches(is_title_sep_char)
}

/// Extract the SSH / mosh destination host from wrapper argv tokens (e.g.
/// `["ssh", "-p", "2222", "kyle@devbox"]` -> `Some("devbox")`).
fn extract_ssh_target(args: &[String]) -> Option<String> {
    let stem = normalize_executable_stem(args.first()?);
    if !matches!(stem.as_str(), "ssh" | "mosh" | "mosh-client") {
        return None;
    }
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg.starts_with('-') {
            if matches!(
                arg.as_str(),
                "-p" | "-l"
                    | "-i"
                    | "-F"
                    | "-J"
                    | "-o"
                    | "-L"
                    | "-R"
                    | "-D"
                    | "-W"
                    | "-b"
                    | "-c"
                    | "-E"
                    | "-I"
                    | "-m"
                    | "-O"
                    | "-Q"
                    | "-S"
                    | "-w"
            ) {
                skip_next = true;
            }
            continue;
        }
        let host = arg.rsplit_once('@').map_or(arg.as_str(), |(_, h)| h).trim();
        if !host.is_empty() {
            return Some(host.to_string());
        }
    }
    None
}

/// Format live foreground `argv` into a concise, human-readable shell command
/// string (normalizing binary paths and unwrapping runtime launchers for AI
/// coding agents). Returns `None` for empty args or interactive shells.
pub fn format_foreground_command(args: &[String]) -> Option<String> {
    if args.is_empty() {
        return None;
    }

    // Unwrap `env [KEY=VAL ...] cmd ...` and `exec cmd ...`.
    let mut start = 0usize;
    while start < args.len() {
        let stem = normalize_executable_stem(&args[start]);
        if stem == "env" {
            start += 1;
            while start < args.len() && (args[start].starts_with('-') || args[start].contains('='))
            {
                start += 1;
            }
        } else if stem == "exec" {
            start += 1;
        } else {
            break;
        }
    }

    let slice = args.get(start..)?;
    let first = slice.first()?;
    if is_shell_executable(first) {
        return None;
    }

    if let Some((agent, idx)) = agent_from_args(slice) {
        let mut parts = vec![agent.canonical_cli().to_string()];
        for arg in slice.iter().skip(idx + 1) {
            let trimmed = arg.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        return Some(collapse_whitespace(&parts.join(" ")));
    }

    let bin = normalize_command_display_token(first);
    if bin.is_empty() {
        return None;
    }
    let mut parts = vec![bin];
    for arg in slice.iter().skip(1) {
        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    Some(collapse_whitespace(&parts.join(" ")))
}

fn normalize_command_display_token(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let base = base.trim_start_matches('-');
    let stripped = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
    stripped.to_string()
}

/// Extract trailing CLI arguments from an agent command line (skipping the
/// agent binary/script token itself).
fn agent_trailing_args(slice: &[String], agent_idx: usize) -> Option<String> {
    let rest: Vec<&str> = slice
        .iter()
        .skip(agent_idx + 1)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if rest.is_empty() {
        None
    } else {
        Some(collapse_whitespace(&rest.join(" ")))
    }
}

/// Extract trailing CLI arguments if `last_command` invoked `agent` (e.g.
/// `"claude --resume"` -> `Some("--resume")`).
fn agent_args_from_last_command(agent: AiAgent, last_command: Option<&str>) -> Option<String> {
    let cmd = last_command?.trim();
    if cmd.is_empty() {
        return None;
    }
    let tokens: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
    let (found, idx) = agent_from_args(&tokens)?;
    if found != agent {
        return None;
    }
    agent_trailing_args(&tokens, idx)
}

fn cwd_basename(cwd: Option<&Path>) -> Option<String> {
    let name = cwd?.file_name()?.to_str()?.trim();
    if name.is_empty() || name == "/" {
        None
    } else {
        Some(name.to_string())
    }
}

/// Derive the ideal (un-uniquified) buffer name for a terminal from its live
/// state.
pub fn format_terminal_name(input: TerminalNameInput<'_>) -> String {
    let fg_is_shell = input
        .foreground_args
        .first()
        .is_some_and(|a| is_shell_executable(a));
    let fg_is_wrapper = input
        .foreground_args
        .first()
        .is_some_and(|a| is_session_wrapper(a));

    // 1. Active AI coding agent: `Claude · <task/args/cwd>`, `Antigravity · …`, etc.
    //    Never let a stale OSC title override an interactive shell that is
    //    confirmed to be back in the foreground.
    let fg_agent = agent_from_args(input.foreground_args);
    let launched_agent = (!input.is_shell_launch)
        .then(|| agent_from_token(input.launched_executable))
        .flatten();
    let title_agent = (!fg_is_shell && (input.foreground_args.is_empty() || fg_is_wrapper))
        .then(|| agent_from_title(input.title))
        .flatten();

    if let Some(agent) = fg_agent.map(|(a, _)| a).or(launched_agent).or(title_agent) {
        let detail = clean_agent_osc_title(agent, input.title)
            .or_else(|| {
                fg_agent.and_then(|(_, idx)| agent_trailing_args(input.foreground_args, idx))
            })
            .or_else(|| {
                if launched_agent == Some(agent) && !input.launched_args.is_empty() {
                    Some(collapse_whitespace(&input.launched_args.join(" ")))
                } else {
                    None
                }
            })
            .or_else(|| agent_args_from_last_command(agent, input.last_command))
            .or_else(|| {
                fg_is_wrapper
                    .then(|| extract_ssh_target(input.foreground_args))
                    .flatten()
            })
            .or_else(|| cwd_basename(input.cwd));

        return join_name_and_detail(agent.display_name(), detail.as_deref());
    }

    // 2. Interactive shell terminal: `<shell>` or `<shell> · <running or last command>`.
    if input.is_shell_launch || is_shell_executable(input.launched_executable) {
        let shell = {
            let s = normalize_executable_stem(input.launched_executable);
            if s.is_empty() {
                "terminal".to_string()
            } else {
                s
            }
        };

        let last_cmd = input
            .last_command
            .map(collapse_whitespace)
            .filter(|s| !s.is_empty());

        let detail = if !fg_is_shell && !input.foreground_args.is_empty() {
            if input.command_running && last_cmd.is_some() {
                last_cmd
            } else {
                format_foreground_command(input.foreground_args).or(last_cmd)
            }
        } else {
            last_cmd
        };

        return join_name_and_detail(&shell, detail.as_deref());
    }

    // 3. Direct non-shell program launch (`M-x term-run <prog> <args>`).
    let prog = {
        let p = normalize_command_display_token(input.launched_executable);
        if p.is_empty() {
            "terminal".to_string()
        } else {
            p
        }
    };
    let detail = if !input.launched_args.is_empty() {
        let joined = collapse_whitespace(&input.launched_args.join(" "));
        (!joined.is_empty()).then_some(joined)
    } else {
        None
    };
    join_name_and_detail(&prog, detail.as_deref())
}

fn join_name_and_detail(primary: &str, detail: Option<&str>) -> String {
    let Some(raw) = detail else {
        return primary.to_string();
    };
    let truncated = truncate_detail(raw, MAX_DETAIL_CHARS);
    if truncated.is_empty() {
        primary.to_string()
    } else {
        format!("{primary}{NAME_SEP}{truncated}")
    }
}

/// Collapse runs of whitespace / control characters into single spaces and trim.
pub fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Truncate `raw` to at most `max_chars` characters, preferring a word boundary
/// when possible and appending `…`.
fn truncate_detail(raw: &str, max_chars: usize) -> String {
    let clean = collapse_whitespace(raw);
    if clean.chars().count() <= max_chars {
        return clean;
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let budget = max_chars - 1;
    let prefix: String = clean.chars().take(budget).collect();
    let trimmed = if let Some(space_idx) = prefix.rfind(' ')
        && prefix[..space_idx].chars().count() >= budget / 2
    {
        prefix[..space_idx].trim_end()
    } else {
        prefix.trim_end()
    };
    format!("{trimmed}…")
}

/// Strip an Emacs-style uniquify suffix (`<2>`, `<3>`, …) from a buffer name.
fn strip_numeric_uniquify_suffix(name: &str) -> &str {
    if let Some(idx) = name.rfind('<')
        && name.ends_with('>')
        && idx > 0
    {
        let inner = &name[idx + 1..name.len() - 1];
        if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
            return &name[..idx];
        }
    }
    name
}

/// Pick a unique buffer name for `desired` without churning an already-unique
/// `<N>` name belonging to the same terminal (`current`).
///
/// `is_taken` should return `true` when another buffer (or this buffer itself)
/// currently uses the candidate name.
pub fn unique_terminal_name(
    desired: &str,
    current: Option<&str>,
    is_taken: impl Fn(&str) -> bool,
) -> String {
    let base = if desired.trim().is_empty() {
        "terminal"
    } else {
        desired.trim()
    };

    if current == Some(base) {
        return base.to_string();
    }

    // If this terminal already holds `base<N>` and `base` itself is still owned
    // by another buffer, keep `current` stable instead of renumbering.
    if let Some(cur) = current
        && strip_numeric_uniquify_suffix(cur) == base
        && is_taken(base)
    {
        return cur.to_string();
    }

    if !is_taken(base) {
        return base.to_string();
    }

    let mut n = 2usize;
    loop {
        let candidate = format!("{base}<{n}>");
        if current == Some(candidate.as_str()) || !is_taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn formats_interactive_shell_fresh_running_and_last_command() {
        // Fresh zsh with nothing run yet.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["-zsh"]),
                ..Default::default()
            }),
            "zsh"
        );

        // Running a command via shell integration (`command_running = true`).
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["rustc", "--crate-name", "macros"]),
                last_command: Some("cargo test -p rustty"),
                command_running: true,
                ..Default::default()
            }),
            "zsh · cargo test -p rustty"
        );

        // Back at the shell prompt: retains last ran command.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["-zsh"]),
                last_command: Some("git status"),
                command_running: false,
                ..Default::default()
            }),
            "zsh · git status"
        );

        // Fallback to foreground argv when shell integration didn't report a command.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/usr/bin/bash",
                is_shell_launch: true,
                foreground_args: &vecs(&["/usr/bin/pytest", "tests/"]),
                ..Default::default()
            }),
            "bash · pytest tests/"
        );

        // After quitting Claude back to zsh, stale Claude OSC title does NOT stick.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["-zsh"]),
                title: "✳ Fix terminal naming",
                last_command: Some("claude"),
                command_running: false,
                ..Default::default()
            }),
            "zsh · claude"
        );
    }

    #[test]
    fn formats_ai_agents_with_osc_titles_args_and_fallbacks() {
        let cwd = PathBuf::from("/Users/dev/repos/macros");

        // Claude Code with active task OSC title.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["node", "/opt/homebrew/bin/claude"]),
                title: "✳ Fix terminal naming",
                last_command: Some("claude"),
                command_running: true,
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Claude · Fix terminal naming"
        );

        // Claude Code with boilerplate title falls back to CLI flags.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["node", "/opt/homebrew/bin/claude", "--resume"]),
                title: "✳ Claude Code",
                last_command: Some("claude --resume"),
                command_running: true,
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Claude · --resume"
        );

        // Claude Code with boilerplate title and no flags falls back to cwd basename.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["claude"]),
                title: "✳ Claude Code",
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Claude · macros"
        );

        // Antigravity with brand-prefixed OSC title.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["node", "/Users/dev/.local/antigravity-cli/index.js"]),
                title: "Antigravity — Rename terminals",
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Antigravity · Rename terminals"
        );

        // Codex via npx with flags.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["npx", "@openai/codex", "--full-auto"]),
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Codex · --full-auto"
        );

        // Cursor Agent and Aider and Gemini and OpenCode.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["cursor-agent"]),
                title: "Cursor Agent: Refactor editor",
                ..Default::default()
            }),
            "Cursor · Refactor editor"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["python3", "-m", "aider", "src/terminal.rs"]),
                ..Default::default()
            }),
            "Aider · src/terminal.rs"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["gemini"]),
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Gemini · macros"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["opencode"]),
                ..Default::default()
            }),
            "OpenCode"
        );

        // Claude running inside SSH wrapper detected via OSC title.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["ssh", "devbox"]),
                title: "✳ Claude Code",
                ..Default::default()
            }),
            "Claude · devbox"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["ssh", "devbox"]),
                title: "Claude Code — Fix remote sync",
                ..Default::default()
            }),
            "Claude · Fix remote sync"
        );
    }

    #[test]
    fn formats_direct_term_run_programs_and_truncates_long_details() {
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "htop",
                launched_args: &vecs(&["-d", "5"]),
                is_shell_launch: false,
                ..Default::default()
            }),
            "htop · -d 5"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/opt/homebrew/bin/lazygit",
                is_shell_launch: false,
                ..Default::default()
            }),
            "lazygit"
        );

        let long = format_terminal_name(TerminalNameInput {
            launched_executable: "/bin/zsh",
            is_shell_launch: true,
            last_command: Some("cargo test --workspace --all-targets -- --nocapture"),
            ..Default::default()
        });
        assert!(long.starts_with("zsh · cargo test"));
        assert!(long.ends_with('…'));
        assert!(long.chars().count() <= "zsh · ".chars().count() + MAX_DETAIL_CHARS);
    }

    #[test]
    fn unique_terminal_name_avoids_collisions_and_churn() {
        let taken = ["zsh", "zsh<2>"];
        let is_taken = |n: &str| taken.contains(&n);

        assert_eq!(unique_terminal_name("zsh", None, is_taken), "zsh<3>");
        assert_eq!(unique_terminal_name("zsh", Some("zsh"), is_taken), "zsh");
        // Already holds `zsh<2>` while `zsh` is taken: stays stably `zsh<2>`.
        assert_eq!(
            unique_terminal_name("zsh", Some("zsh<2>"), is_taken),
            "zsh<2>"
        );
        // When switching to a fresh command, drops the `<2>` suffix.
        assert_eq!(
            unique_terminal_name("zsh · cargo test", Some("zsh<2>"), is_taken),
            "zsh · cargo test"
        );
    }

    #[test]
    fn format_foreground_command_unwraps_agents_and_env() {
        assert_eq!(
            format_foreground_command(&vecs(&["node", "/opt/homebrew/bin/claude", "--resume"])),
            Some("claude --resume".to_string())
        );
        assert_eq!(
            format_foreground_command(&vecs(&["env", "RUST_LOG=debug", "cargo", "test"])),
            Some("cargo test".to_string())
        );
        assert_eq!(format_foreground_command(&vecs(&["-zsh"])), None);
    }
}
