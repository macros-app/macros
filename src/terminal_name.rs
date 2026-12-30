//! Dynamic, human-readable naming for embedded and remote terminal buffers.
//!
//! Replaces generic `*terminal*<N>` names with names reflecting the active AI
//! coding agent + last prompt/command sent (`Claude · fix terminal naming`,
//! `Antigravity · implement spell-prog-mode`), interactive shell + running/last
//! command (`zsh · cargo test`, `bash · git status`, `zsh`), or directly
//! launched CLI program (`nvim · src/terminal.rs`, `htop`).

use std::path::Path;
use std::time::{Duration, Instant};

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
    /// Most recent prompt/command submitted interactively to an active AI coding agent.
    pub last_agent_command: Option<&'a str>,
    /// `true` while a shell command is actively executing (between OSC 133;C and 133;D/A).
    pub command_running: bool,
    /// Live working directory (OSC 7 or launch directory).
    pub cwd: Option<&'a Path>,
}

/// Known AI coding agents rendered with capitalized product names and the last
/// prompt/command sent (`Claude · fix terminal naming`, `Antigravity · add tests`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiAgent {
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
    /// All recognized AI coding agents in display order.
    pub const ALL: &'static [Self] = &[
        Self::Claude,
        Self::Antigravity,
        Self::Codex,
        Self::Gemini,
        Self::Cursor,
        Self::Copilot,
        Self::Aider,
        Self::OpenCode,
    ];

    pub const fn display_name(self) -> &'static str {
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

    /// CLI executables tried in order when detecting whether this coding agent
    /// is installed and launching it in an embedded terminal.
    pub const fn launch_candidates(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["claude"],
            Self::Antigravity => &["agy", "antigravity"],
            Self::Codex => &["codex"],
            Self::Gemini => &["gemini"],
            // `cursor` is the GUI editor binary; `cursor-agent` is the terminal CLI.
            Self::Cursor => &["cursor-agent"],
            Self::Copilot => &["copilot"],
            Self::Aider => &["aider"],
            Self::OpenCode => &["opencode"],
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

/// Detect which recognized AI coding agent CLIs are installed on `PATH`,
/// returning `(agent, executable_name)` pairs in [`AiAgent::ALL`] order.
pub fn detect_installed_agents() -> Vec<(AiAgent, String)> {
    detect_installed_agents_with(crate::util::executable_find)
}

/// Testable core of [`detect_installed_agents`] using a custom executable finder.
pub fn detect_installed_agents_with(
    find: impl Fn(&str) -> Option<std::path::PathBuf>,
) -> Vec<(AiAgent, String)> {
    let mut found = Vec::new();
    for &agent in AiAgent::ALL {
        if let Some(&exe) = agent
            .launch_candidates()
            .iter()
            .find(|candidate| find(candidate).is_some())
        {
            found.push((agent, exe.to_string()));
        }
    }
    found
}

/// Recognize an [`AiAgent`] from a CLI program name or path (e.g. `"claude"`,
/// `"agy"`, `"/opt/homebrew/bin/codex"`).
pub fn detect_agent_from_program(program: &str) -> Option<AiAgent> {
    agent_from_token(program)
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

/// Returns `true` when `args` looks like an interactive shell itself (e.g.
/// `["-zsh"]`, `["/bin/bash", "--login"]`) rather than a shell executing a `-c`
/// command or wrapper script (e.g. `["/bin/sh", "/usr/local/bin/agy"]`).
pub(crate) fn is_interactive_shell_args(args: &[String]) -> bool {
    let Some(first) = args.first() else {
        return false;
    };
    if !is_shell_executable(first) {
        return false;
    }
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(arg.as_str(), "-c" | "-lc" | "-ic" | "-Command" | "-command") {
            return false;
        }
        if matches!(arg.as_str(), "-o" | "+o" | "--rcfile" | "--init-file") {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') || arg.starts_with('+') {
            // Combined short flags like `-lc` containing `c` execute a command.
            if !arg.starts_with("--") && arg[1..].contains('c') {
                return false;
            }
            continue;
        }
        // A positional argument to a shell is a script file being executed.
        return false;
    }
    true
}

fn is_session_wrapper(token: &str) -> bool {
    matches!(
        normalize_executable_stem(token).as_str(),
        "ssh" | "mosh" | "mosh-client" | "tmux" | "screen" | "zellij"
    )
}

/// Returns `true` when `cmd` invokes an interactive TUI, pager, editor, or
/// remote session wrapper whose exit is normally user-initiated rather than a
/// batch command finishing (and therefore should not fire a completion banner).
pub fn is_interactive_tui_command(cmd: &str) -> bool {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let stem = normalize_executable_stem(tok);
        if stem == "env" {
            i += 1;
            while i < tokens.len() && (tokens[i].starts_with('-') || tokens[i].contains('=')) {
                i += 1;
            }
        } else if stem == "exec" || (tok.contains('=') && !tok.starts_with('=')) {
            i += 1;
        } else {
            break;
        }
    }
    let Some(tok) = tokens.get(i) else {
        return false;
    };
    let first = normalize_executable_stem(tok);
    matches!(
        first.as_str(),
        "vi" | "vim"
            | "nvim"
            | "nano"
            | "pico"
            | "emacs"
            | "helix"
            | "hx"
            | "kak"
            | "micro"
            | "less"
            | "more"
            | "most"
            | "man"
            | "info"
            | "top"
            | "htop"
            | "btop"
            | "atop"
            | "glances"
            | "lazygit"
            | "tig"
            | "gitui"
            | "k9s"
            | "ranger"
            | "yazi"
            | "lf"
            | "nnn"
            | "mc"
            | "fzf"
            | "ncdu"
            | "ssh"
            | "mosh"
            | "mosh-client"
            | "sftp"
            | "telnet"
            | "tmux"
            | "screen"
            | "zellij"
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

    if is_runtime_launcher(&stem) || is_shell_executable(first) {
        let mut skip_next = false;
        for (idx, arg) in args.iter().enumerate().skip(1) {
            if skip_next {
                skip_next = false;
                continue;
            }
            if is_shell_executable(first)
                && matches!(arg.as_str(), "-c" | "-lc" | "-ic" | "-o" | "+o")
            {
                skip_next = true;
                continue;
            }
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

/// Extract a clean task/session subtitle from an AI agent's OSC window title,
/// rejecting boilerplate brand titles and titles that only repeat the current
/// repository/folder name (e.g. `"Antigravity — macros"`).
fn clean_agent_osc_title(agent: AiAgent, raw_title: &str, cwd: Option<&Path>) -> Option<String> {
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
    // Reject OSC titles that just echo the working directory / repo basename
    // (e.g. `"Antigravity — macros"` in `.../macros`).
    if cwd_basename(cwd).is_some_and(|dir| final_clean.eq_ignore_ascii_case(&dir)) {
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
    let (found, idx) = agent_from_command_tokens(&tokens)?;
    if found != agent {
        return None;
    }
    agent_trailing_args(&tokens, idx)
}

/// Detect an AI coding agent from shell command tokens, skipping leading
/// `KEY=VAL` environment assignments, `env`, and `exec`.
fn agent_from_command_tokens(tokens: &[String]) -> Option<(AiAgent, usize)> {
    let mut start = 0usize;
    while start < tokens.len() {
        let tok = &tokens[start];
        let stem = normalize_executable_stem(tok);
        if stem == "env" {
            start += 1;
            while start < tokens.len()
                && (tokens[start].starts_with('-') || tokens[start].contains('='))
            {
                start += 1;
            }
        } else if stem == "exec" || (tok.contains('=') && !tok.starts_with('=')) {
            start += 1;
        } else {
            break;
        }
    }
    let (agent, rel_idx) = agent_from_args(tokens.get(start..)?)?;
    Some((agent, start + rel_idx))
}

fn agent_from_last_command(last_command: Option<&str>) -> Option<AiAgent> {
    let cmd = last_command?.trim();
    if cmd.is_empty() {
        return None;
    }
    let tokens: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
    agent_from_command_tokens(&tokens).map(|(a, _)| a)
}

fn cwd_basename(cwd: Option<&Path>) -> Option<String> {
    let name = cwd?.file_name()?.to_str()?.trim();
    if name.is_empty() || name == "/" {
        None
    } else {
        Some(name.to_string())
    }
}

/// Identify the currently active AI coding agent (if any) from live terminal
/// metadata. Uses the exact same detection rules as [`format_terminal_name`].
pub fn detect_active_agent(input: &TerminalNameInput<'_>) -> Option<AiAgent> {
    let fg_is_shell = is_interactive_shell_args(input.foreground_args);
    let fg_is_wrapper = input
        .foreground_args
        .first()
        .is_some_and(|a| is_session_wrapper(a));

    let fg_agent = agent_from_args(input.foreground_args).map(|(a, _)| a);
    let launched_agent = (!input.is_shell_launch)
        .then(|| agent_from_token(input.launched_executable))
        .flatten();
    let cmd_agent = (input.command_running && !fg_is_shell)
        .then(|| agent_from_last_command(input.last_command))
        .flatten();
    let title_agent = (!fg_is_shell && (input.foreground_args.is_empty() || fg_is_wrapper))
        .then(|| agent_from_title(input.title))
        .flatten();

    fg_agent.or(launched_agent).or(cmd_agent).or(title_agent)
}

/// Identify an AI coding agent from a terminal buffer's auto-generated name
/// (e.g. `"Claude · fix tests"`, `"devbox:Antigravity · add icons<2>"`,
/// `"Cursor"`). Used for remote multiplexed terminals and icon resolution when
/// only the buffer name is available.
pub fn detect_agent_from_buffer_name(name: &str) -> Option<AiAgent> {
    let trimmed = name.trim();
    let bare = trimmed
        .split_once(':')
        .filter(|(host, rest)| {
            !host.is_empty()
                && !rest.is_empty()
                && !host.contains('/')
                && !host.contains('\\')
                && !host.starts_with('*')
                && !host.contains(char::is_whitespace)
        })
        .map_or(trimmed, |(_, rest)| rest);
    let no_uniq = bare
        .rsplit_once('<')
        .filter(|(_, suffix)| {
            suffix.ends_with('>')
                && suffix.len() > 1
                && suffix[..suffix.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit())
        })
        .map_or(bare, |(prefix, _)| prefix);
    let primary = no_uniq.split(NAME_SEP).next().unwrap_or(no_uniq).trim();
    if primary.is_empty() {
        return None;
    }
    let lower = primary.to_ascii_lowercase();
    match lower.as_str() {
        "claude" | "claude code" | "claude-code" => Some(AiAgent::Claude),
        "antigravity" | "antigravity cli" | "antigravity-cli" | "agy" => Some(AiAgent::Antigravity),
        "cursor" | "cursor agent" | "cursor-agent" | "cursor cli" | "cursor-cli" => {
            Some(AiAgent::Cursor)
        }
        "codex" | "openai codex" | "codex cli" | "codex-cli" => Some(AiAgent::Codex),
        "gemini" | "gemini cli" | "gemini-cli" => Some(AiAgent::Gemini),
        "copilot" | "github copilot" | "github-copilot-cli" => Some(AiAgent::Copilot),
        "aider" | "aider chat" | "aider-chat" => Some(AiAgent::Aider),
        "opencode" | "open-code" => Some(AiAgent::OpenCode),
        _ => agent_from_token(primary),
    }
}

/// Derive the ideal (un-uniquified) buffer name for a terminal from its live
/// state.
pub fn format_terminal_name(input: TerminalNameInput<'_>) -> String {
    let fg_is_shell = is_interactive_shell_args(input.foreground_args);
    let fg_is_wrapper = input
        .foreground_args
        .first()
        .is_some_and(|a| is_session_wrapper(a));

    // 1. Active AI coding agent: `<Agent> · <last command sent>`, falling back
    //    to a non-repo OSC task title, CLI args, or SSH target (never the raw
    //    repo/folder name). Never let a stale OSC title override an interactive
    //    shell that is confirmed to be back in the foreground.
    let fg_agent = agent_from_args(input.foreground_args);
    let launched_agent = (!input.is_shell_launch)
        .then(|| agent_from_token(input.launched_executable))
        .flatten();
    let cmd_agent = (input.command_running && !fg_is_shell)
        .then(|| agent_from_last_command(input.last_command))
        .flatten();
    let title_agent = (!fg_is_shell && (input.foreground_args.is_empty() || fg_is_wrapper))
        .then(|| agent_from_title(input.title))
        .flatten();

    if let Some(agent) = fg_agent
        .map(|(a, _)| a)
        .or(launched_agent)
        .or(cmd_agent)
        .or(title_agent)
    {
        let detail = input
            .last_agent_command
            .map(collapse_whitespace)
            .filter(|s| !s.is_empty())
            .or_else(|| clean_agent_osc_title(agent, input.title, input.cwd))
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
            });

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

/// Maximum characters buffered in [`AgentPromptTracker`]'s pending prompt draft
/// (well above [`MAX_DETAIL_CHARS`], bounded so huge pastes stay cheap).
const MAX_AGENT_DRAFT_CHARS: usize = 512;

#[derive(Debug, Default)]
enum EscParseState {
    #[default]
    Normal,
    Esc,
    Csi(Vec<u8>),
    Ss3,
    Osc {
        saw_esc: bool,
    },
}

/// Outcome of feeding raw PTY input bytes to [`AgentPromptTracker`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentInputOutcome {
    /// `true` when `last_command` changed and the buffer should be auto-renamed.
    pub command_changed: bool,
    /// `true` when the user submitted a non-trivial prompt/command via Enter.
    pub prompt_submitted: bool,
    /// `true` when the user pressed Enter on an empty draft or short confirmation
    /// (`y`, `n`, `1`, …).
    pub empty_or_short_submit: bool,
    /// `true` when any non-submit interactive key input was sent to the agent.
    pub had_non_submit_input: bool,
}

impl AgentInputOutcome {
    fn merge(&mut self, other: Self) {
        self.command_changed |= other.command_changed;
        self.prompt_submitted |= other.prompt_submitted;
        self.empty_or_short_submit |= other.empty_or_short_submit;
        self.had_non_submit_input |= other.had_non_submit_input;
    }
}

/// Lightweight input observer that tracks the last prompt/command submitted to
/// an active AI coding agent (`agy`, `claude`, `codex`, `cursor`, `gemini`,
/// `aider`, `opencode`, `copilot`).
///
/// Understands legacy terminal input, Kitty Keyboard Protocol (`CSI u`,
/// ignoring key-release events), xterm `modifyOtherKeys`, bracketed paste
/// (`CSI 200~`/`201~` and direct `paste()` calls), cursor movement, and basic
/// line editing so the terminal buffer name stays in sync with the latest
/// command sent to the agent.
#[derive(Debug, Default)]
pub struct AgentPromptTracker {
    active_agent: Option<AiAgent>,
    draft: Vec<char>,
    cursor: usize,
    last_command: Option<String>,
    in_bracketed_paste: bool,
    utf8_pending: Vec<u8>,
    esc_state: EscParseState,
}

impl AgentPromptTracker {
    /// Update which AI agent (if any) is currently active in the terminal.
    /// Transitions (launching an agent, switching agents, or exiting back to a
    /// shell) clear the pending draft and previous session's last command.
    pub fn sync_agent(&mut self, agent: Option<AiAgent>) {
        if agent != self.active_agent {
            self.active_agent = agent;
            self.clear_draft();
            self.last_command = None;
            self.in_bracketed_paste = false;
            self.utf8_pending.clear();
            self.esc_state = EscParseState::Normal;
        }
    }

    pub fn active_agent(&self) -> Option<AiAgent> {
        self.active_agent
    }

    pub fn last_command(&self) -> Option<&str> {
        self.last_command.as_deref()
    }

    /// Record pasted text sent via bracketed paste (`t.paste(text)`). Newlines
    /// inside a paste join with spaces without submitting until Enter is pressed.
    pub fn record_paste(&mut self, text: &str) {
        if self.active_agent.is_none() || text.is_empty() {
            return;
        }
        self.utf8_pending.clear();
        for ch in text.chars() {
            if matches!(ch, '\r' | '\n' | '\t') {
                self.insert_char(' ');
            } else if !ch.is_control() {
                self.insert_char(ch);
            }
        }
    }

    /// Feed raw PTY input bytes while an AI agent is active. Returns `true`
    /// when a new command was submitted and `last_command` changed.
    pub fn record_input_bytes(&mut self, bytes: &[u8]) -> bool {
        self.record_input_bytes_detailed(bytes).command_changed
    }

    /// Feed raw PTY input bytes while an AI agent is active, returning both
    /// rename and submission metadata for request-activity tracking.
    pub fn record_input_bytes_detailed(&mut self, bytes: &[u8]) -> AgentInputOutcome {
        let mut outcome = AgentInputOutcome::default();
        if self.active_agent.is_none() || bytes.is_empty() {
            return outcome;
        }
        for &b in bytes {
            outcome.merge(self.feed_byte(b));
        }
        outcome
    }

    fn feed_byte(&mut self, b: u8) -> AgentInputOutcome {
        let state = std::mem::take(&mut self.esc_state);
        match state {
            EscParseState::Normal => self.feed_normal(b),
            EscParseState::Esc => {
                match b {
                    b'[' => self.esc_state = EscParseState::Csi(Vec::new()),
                    b'O' => self.esc_state = EscParseState::Ss3,
                    b']' => self.esc_state = EscParseState::Osc { saw_esc: false },
                    // Alt+Enter inserts a newline in multiline agent composers.
                    b'\r' | b'\n' => {
                        self.insert_char(' ');
                        return AgentInputOutcome {
                            had_non_submit_input: true,
                            ..Default::default()
                        };
                    }
                    // Alt+Backspace deletes previous word.
                    0x7f | 0x08 => {
                        self.delete_prev_word();
                        return AgentInputOutcome {
                            had_non_submit_input: true,
                            ..Default::default()
                        };
                    }
                    _ => {
                        return AgentInputOutcome {
                            had_non_submit_input: true,
                            ..Default::default()
                        };
                    }
                }
                AgentInputOutcome::default()
            }
            EscParseState::Ss3 => {
                match b {
                    b'D' => self.cursor = self.cursor.saturating_sub(1),
                    b'C' => self.cursor = (self.cursor + 1).min(self.draft.len()),
                    b'H' => self.cursor = 0,
                    b'F' => self.cursor = self.draft.len(),
                    _ => {}
                }
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            EscParseState::Osc { saw_esc } => {
                if b == 0x07 || (saw_esc && b == b'\\') {
                    self.esc_state = EscParseState::Normal;
                } else {
                    self.esc_state = EscParseState::Osc { saw_esc: b == 0x1b };
                }
                AgentInputOutcome::default()
            }
            EscParseState::Csi(mut buf) => {
                if (0x40..=0x7e).contains(&b) {
                    self.handle_csi(&buf, b)
                } else {
                    if buf.len() < 64 {
                        buf.push(b);
                    }
                    self.esc_state = EscParseState::Csi(buf);
                    AgentInputOutcome::default()
                }
            }
        }
    }

    fn feed_normal(&mut self, b: u8) -> AgentInputOutcome {
        if b == 0x1b {
            self.utf8_pending.clear();
            self.esc_state = EscParseState::Esc;
            return AgentInputOutcome::default();
        }
        if b >= 0x80 {
            self.utf8_pending.push(b);
            match std::str::from_utf8(&self.utf8_pending) {
                Ok(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    self.utf8_pending.clear();
                    for ch in chars {
                        if !ch.is_control() {
                            self.insert_char(ch);
                        }
                    }
                    return AgentInputOutcome {
                        had_non_submit_input: true,
                        ..Default::default()
                    };
                }
                Err(e) if e.error_len().is_some() || self.utf8_pending.len() >= 4 => {
                    self.utf8_pending.clear();
                }
                Err(_) => {}
            }
            return AgentInputOutcome::default();
        }
        self.utf8_pending.clear();

        if self.in_bracketed_paste {
            match b {
                b'\r' | b'\n' | b'\t' => self.insert_char(' '),
                0x20..=0x7e => self.insert_char(b as char),
                _ => {}
            }
            return AgentInputOutcome {
                had_non_submit_input: true,
                ..Default::default()
            };
        }

        match b {
            b'\r' => self.submit(),
            // Ctrl+J / LF inserts a newline in multiline composers rather than submitting.
            b'\n' => {
                self.insert_char(' ');
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            0x7f | 0x08 => {
                self.backspace();
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            // Ctrl+W: delete previous word.
            0x17 => {
                self.delete_prev_word();
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            // Ctrl+U / Ctrl+C / Ctrl+D: discard pending prompt draft.
            0x15 | 0x03 | 0x04 => {
                self.clear_draft();
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            // Ctrl+A / Ctrl+E / Ctrl+B / Ctrl+F / Ctrl+K: Readline line editing.
            0x01 => {
                self.cursor = 0;
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            0x05 => {
                self.cursor = self.draft.len();
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            0x02 => {
                self.cursor = self.cursor.saturating_sub(1);
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            0x06 => {
                self.cursor = (self.cursor + 1).min(self.draft.len());
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            0x0b => {
                self.draft.truncate(self.cursor);
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            0x20..=0x7e => {
                self.insert_char(b as char);
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            _ => AgentInputOutcome {
                had_non_submit_input: true,
                ..Default::default()
            },
        }
    }

    fn handle_csi(&mut self, params: &[u8], final_byte: u8) -> AgentInputOutcome {
        let param_str = std::str::from_utf8(params).unwrap_or("");
        match final_byte {
            b'u' => self.handle_kitty_csi_u(param_str),
            b'~' => {
                match param_str {
                    "200" => self.in_bracketed_paste = true,
                    "201" => self.in_bracketed_paste = false,
                    // xterm modifyOtherKeys Shift/Alt/Ctrl+Enter inserts a newline.
                    "27;2;13" | "27;3;13" | "27;5;13" => self.insert_char(' '),
                    "3" => self.delete_forward(),
                    "1" | "7" => self.cursor = 0,
                    "4" | "8" => self.cursor = self.draft.len(),
                    _ => {}
                }
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            b'D' if !param_str.starts_with('<') => {
                self.cursor = self.cursor.saturating_sub(1);
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            b'C' if !param_str.starts_with('<') => {
                self.cursor = (self.cursor + 1).min(self.draft.len());
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            b'H' if !param_str.starts_with('<') => {
                self.cursor = 0;
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            b'F' if !param_str.starts_with('<') => {
                self.cursor = self.draft.len();
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            _ => AgentInputOutcome {
                had_non_submit_input: true,
                ..Default::default()
            },
        }
    }

    /// Parse Kitty Keyboard Protocol `CSI key[:shifted][;mods[:event_type][;text_cps]]u`.
    fn handle_kitty_csi_u(&mut self, param_str: &str) -> AgentInputOutcome {
        let mut sections = param_str.split(';');
        let key_part = sections.next().unwrap_or("");
        let mod_part = sections.next().unwrap_or("");
        let text_part = sections.next();

        // Ignore key-release events (`event_type == 3`).
        let mut mod_fields = mod_part.split(':');
        let mods_code: u32 = mod_fields.next().and_then(|s| s.parse().ok()).unwrap_or(1);
        let event_type: u32 = mod_fields.next().and_then(|s| s.parse().ok()).unwrap_or(1);
        if event_type == 3 {
            return AgentInputOutcome::default();
        }

        let mod_bits = mods_code.saturating_sub(1);
        let shift = (mod_bits & 1) != 0;
        let alt = (mod_bits & 2) != 0;
        let ctrl = (mod_bits & 4) != 0;
        let super_key = (mod_bits & 8) != 0;

        let mut key_fields = key_part.split(':');
        let codepoint: u32 = match key_fields.next().and_then(|s| s.parse().ok()) {
            Some(cp) => cp,
            None => return AgentInputOutcome::default(),
        };
        let shifted_cp: Option<u32> = key_fields.next().and_then(|s| s.parse().ok());

        if ctrl && !alt && !super_key {
            match codepoint {
                99 | 117 | 100 => self.clear_draft(),    // Ctrl+C / U / D
                119 => self.delete_prev_word(),          // Ctrl+W
                104 => self.backspace(),                 // Ctrl+H
                106 => self.insert_char(' '),            // Ctrl+J (newline)
                109 => return self.submit(),             // Ctrl+M (Enter)
                97 => self.cursor = 0,                   // Ctrl+A
                101 => self.cursor = self.draft.len(),   // Ctrl+E
                107 => self.draft.truncate(self.cursor), // Ctrl+K
                _ => {}
            }
            return AgentInputOutcome {
                had_non_submit_input: true,
                ..Default::default()
            };
        }

        if alt || super_key {
            match codepoint {
                13 if alt && !super_key => self.insert_char(' '), // Alt+Enter
                127 | 8 if alt && !super_key => self.delete_prev_word(),
                _ => {}
            }
            return AgentInputOutcome {
                had_non_submit_input: true,
                ..Default::default()
            };
        }

        match codepoint {
            13 => {
                if shift {
                    self.insert_char(' ');
                    AgentInputOutcome {
                        had_non_submit_input: true,
                        ..Default::default()
                    }
                } else {
                    self.submit()
                }
            }
            127 | 8 => {
                self.backspace();
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
            9 | 27 => AgentInputOutcome {
                had_non_submit_input: true,
                ..Default::default()
            },
            _ => {
                if let Some(txt) = text_part
                    && !txt.is_empty()
                {
                    for cp_str in txt.split(':') {
                        if let Ok(cp) = cp_str.parse::<u32>()
                            && let Some(ch) = char::from_u32(cp)
                            && !ch.is_control()
                        {
                            self.insert_char(ch);
                        }
                    }
                    return AgentInputOutcome {
                        had_non_submit_input: true,
                        ..Default::default()
                    };
                }
                let effective = if shift {
                    shifted_cp.unwrap_or(codepoint)
                } else {
                    codepoint
                };
                if let Some(ch) = char::from_u32(effective)
                    && !ch.is_control()
                {
                    let ch = if shift && shifted_cp.is_none() && ch.is_ascii_lowercase() {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    self.insert_char(ch);
                }
                AgentInputOutcome {
                    had_non_submit_input: true,
                    ..Default::default()
                }
            }
        }
    }

    fn insert_char(&mut self, ch: char) {
        if self.draft.len() >= MAX_AGENT_DRAFT_CHARS {
            return;
        }
        let idx = self.cursor.min(self.draft.len());
        self.draft.insert(idx, ch);
        self.cursor = idx + 1;
    }

    fn backspace(&mut self) {
        if self.cursor > 0 && self.cursor <= self.draft.len() {
            self.cursor -= 1;
            self.draft.remove(self.cursor);
        }
    }

    fn delete_forward(&mut self) {
        if self.cursor < self.draft.len() {
            self.draft.remove(self.cursor);
        }
    }

    fn delete_prev_word(&mut self) {
        let mut end = self.cursor.min(self.draft.len());
        let mut start = end;
        while start > 0 && self.draft[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !self.draft[start - 1].is_whitespace() {
            start -= 1;
        }
        if start < end {
            self.draft.drain(start..end);
            end = start;
        }
        self.cursor = end;
    }

    fn clear_draft(&mut self) {
        self.draft.clear();
        self.cursor = 0;
    }

    fn submit(&mut self) -> AgentInputOutcome {
        let raw: String = self.draft.iter().collect();
        self.clear_draft();
        let cleaned = collapse_whitespace(&raw);
        if !is_meaningful_agent_command(&cleaned) {
            return AgentInputOutcome {
                empty_or_short_submit: true,
                ..Default::default()
            };
        }
        let command_changed = self.last_command.as_deref() != Some(cleaned.as_str());
        if command_changed {
            self.last_command = Some(cleaned);
        }
        AgentInputOutcome {
            command_changed,
            prompt_submitted: true,
            ..Default::default()
        }
    }
}

/// Duration after interactive user input / paste / mouse / focus / resize
/// during which PTY output is treated as UI echo rather than autonomous agent
/// request processing.
pub const AGENT_USER_ECHO_WINDOW: Duration = Duration::from_millis(350);

/// Duration of quiet after the last observed processing activity before an AI
/// agent is considered idle (when no explicit `OSC 9;4;0`, `BEL`, or idle title
/// cleared it first).
pub const AGENT_IDLE_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Short suppression window after an explicit completion signal (`OSC 9;4;0`,
/// `BEL`, or spinner-to-idle title transition) so trailing prompt redraws do
/// not immediately re-trigger heuristic activity.
pub const AGENT_COMPLETION_QUIET_WINDOW: Duration = Duration::from_millis(500);

/// Grace period right after an interactive AI agent launches during which
/// welcome/banner rendering is not mistaken for an active chat request.
pub const AGENT_STARTUP_GRACE: Duration = Duration::from_millis(1_500);

/// Sustained autonomous-output confirmation window: two distinct visible-text
/// updates at least [`AGENT_BURST_MIN_SPACING`] apart within [`AGENT_BURST_WINDOW`]
/// infer active processing even without a locally observed prompt submission
/// (e.g. after approving a tool call, launching with CLI prompt args, or over SSH).
pub const AGENT_BURST_WINDOW: Duration = Duration::from_millis(1_500);
pub const AGENT_BURST_MIN_SPACING: Duration = Duration::from_millis(120);

/// Returns `true` when an AI agent's OSC window title starts with an active
/// spinner glyph (e.g. Braille spinner `⠋`..`⠏`, `⠂`, `⠐`, rotating arcs, or
/// Gemini CLI's `✦` working star).
pub fn title_has_active_spinner(agent: Option<AiAgent>, title: &str) -> bool {
    let Some(first) = title.trim_start().chars().next() else {
        return false;
    };
    if matches!(first, '\u{2801}'..='\u{28FF}') {
        return true;
    }
    if matches!(
        first,
        '◐' | '◓'
            | '◑'
            | '◒'
            | '◴'
            | '◷'
            | '◶'
            | '◵'
            | '◜'
            | '◠'
            | '◝'
            | '◞'
            | '◡'
            | '◟'
            | '▖'
            | '▘'
            | '▝'
            | '▗'
            | '⏳'
            | '⌛'
            | '🔄'
    ) {
        return true;
    }
    agent == Some(AiAgent::Gemini) && first == '✦'
}

/// Returns `true` when an AI agent's OSC window title starts with an explicit
/// idle / ready / waiting-for-user marker (e.g. Claude Code's `✳`, Gemini CLI's
/// `◇` or `✋`, or a completion checkmark).
pub fn title_has_idle_marker(title: &str) -> bool {
    let Some(first) = title.trim_start().chars().next() else {
        return false;
    };
    matches!(first, '✳' | '◇' | '✋' | '✓' | '✔' | '✅')
}

/// Tracks whether an interactive AI coding agent / chatbot terminal (whose OS
/// process stays running until the user quits) is currently processing a chat
/// request versus sitting idle at its input prompt.
///
/// Combines explicit terminal protocols (`OSC 9;4` progress, OSC 0/2 title
/// spinners and idle glyphs, `BEL` completion notifications) with prompt
/// submission tracking and unsolicited visible-text PTY output detection so
/// animated running indicators stay off while idle and animate only while the
/// agent is actively processing requests.
#[derive(Debug, Default)]
pub struct AgentActivityTracker {
    active_agent: Option<AiAgent>,
    osc_progress_active: bool,
    title_spinner_active: bool,
    active_until: Option<Instant>,
    suppress_output_until: Option<Instant>,
    startup_grace_until: Option<Instant>,
    burst_first_at: Option<Instant>,
    /// `true` when the most recent transition to idle was driven by an explicit
    /// completion signal (`OSC 9;4` clearing, title spinner stopping / idle
    /// marker, or `BEL`), as opposed to the 2s heuristic quiet timeout.
    last_completion_explicit: bool,
}

impl AgentActivityTracker {
    /// Synchronize the currently active AI agent. Transitions reset all
    /// activity state and enter a brief startup grace window so welcome banner
    /// rendering is not mistaken for an active chat request.
    pub fn sync_agent(&mut self, agent: Option<AiAgent>, now: Instant) {
        if agent != self.active_agent {
            self.active_agent = agent;
            self.osc_progress_active = false;
            self.title_spinner_active = false;
            self.active_until = None;
            self.suppress_output_until = None;
            self.burst_first_at = None;
            self.startup_grace_until = agent.map(|_| now + AGENT_STARTUP_GRACE);
            self.last_completion_explicit = false;
        }
    }

    pub fn clear(&mut self) {
        self.osc_progress_active = false;
        self.title_spinner_active = false;
        self.active_until = None;
        self.suppress_output_until = None;
        self.startup_grace_until = None;
        self.burst_first_at = None;
        self.last_completion_explicit = false;
    }

    /// Record an `OSC 9;4` terminal progress state change.
    pub fn on_osc_progress(&mut self, state: rustty::ProgressState, now: Instant) {
        if self.active_agent.is_none() {
            return;
        }
        if state.is_active() {
            self.osc_progress_active = true;
            self.suppress_output_until = None;
            self.startup_grace_until = None;
            self.burst_first_at = None;
            self.last_completion_explicit = false;
        } else {
            let was_processing = self.is_processing(now);
            let in_startup_grace = self.startup_grace_until.is_some_and(|until| now < until);
            self.osc_progress_active = false;
            self.title_spinner_active = false;
            self.active_until = None;
            self.burst_first_at = None;
            self.suppress_output_until = Some(now + AGENT_COMPLETION_QUIET_WINDOW);
            if was_processing && !in_startup_grace {
                self.last_completion_explicit = true;
            }
        }
    }

    /// Record an `OSC 0` / `OSC 2` window title update from the agent.
    pub fn on_title_changed(&mut self, title: &str, now: Instant) {
        if self.active_agent.is_none() {
            return;
        }
        if title_has_active_spinner(self.active_agent, title) {
            self.title_spinner_active = true;
            self.suppress_output_until = None;
            self.startup_grace_until = None;
            self.burst_first_at = None;
            self.last_completion_explicit = false;
        } else {
            let was_processing = self.is_processing(now);
            let in_startup_grace = self.startup_grace_until.is_some_and(|until| now < until);
            let was_spinning = std::mem::replace(&mut self.title_spinner_active, false);
            if was_spinning || title_has_idle_marker(title) {
                self.active_until = None;
                self.burst_first_at = None;
                self.suppress_output_until = Some(now + AGENT_COMPLETION_QUIET_WINDOW);
                if was_spinning || (was_processing && !in_startup_grace) {
                    self.last_completion_explicit = true;
                }
            }
        }
    }

    /// Record a terminal bell (`BEL` / `0x07`), commonly emitted by CLI agents
    /// when a response completes or user approval is required.
    pub fn on_bell(&mut self, now: Instant) {
        if self.active_agent.is_none() || self.osc_progress_active {
            return;
        }
        let was_processing = self.is_processing(now);
        self.title_spinner_active = false;
        self.active_until = None;
        self.burst_first_at = None;
        self.suppress_output_until = Some(now + AGENT_COMPLETION_QUIET_WINDOW);
        if was_processing {
            self.last_completion_explicit = true;
        }
    }

    /// Consume whether the latest completion transition came from an explicit
    /// completion signal (`OSC 9;4`, title spinner/idle marker, or `BEL`)
    /// rather than the 2s heuristic output-quiet timeout.
    pub fn take_explicit_completion(&mut self) -> bool {
        std::mem::replace(&mut self.last_completion_explicit, false)
    }

    /// Record user keyboard input processed by [`AgentPromptTracker`].
    pub fn on_user_input(&mut self, outcome: AgentInputOutcome, now: Instant) {
        if self.active_agent.is_none() {
            return;
        }
        if outcome.prompt_submitted {
            self.suppress_output_until = None;
            self.startup_grace_until = None;
            self.burst_first_at = None;
            self.active_until = Some(now + AGENT_IDLE_TIMEOUT);
            self.last_completion_explicit = false;
        } else if outcome.empty_or_short_submit {
            // Do not immediately flash dots on a blank Enter or `n` rejection,
            // but lift echo suppression so subsequent agent streaming after a
            // tool-approval Enter / `y` is picked up promptly.
            self.suppress_output_until = None;
            self.startup_grace_until = None;
            self.burst_first_at = None;
        } else if outcome.had_non_submit_input {
            self.suppress_output_until = Some(now + AGENT_USER_ECHO_WINDOW);
            self.burst_first_at = None;
        }
    }

    /// Record a paste into the agent composer (echo only; does not submit).
    pub fn on_user_paste(&mut self, now: Instant) {
        if self.active_agent.is_none() {
            return;
        }
        self.suppress_output_until = Some(now + AGENT_USER_ECHO_WINDOW);
        self.burst_first_at = None;
    }

    /// Record a local UI interaction forwarded to the PTY (mouse, focus, or
    /// resize) whose immediate redraw must not be treated as chat processing.
    pub fn on_local_interaction(&mut self, now: Instant) {
        if self.active_agent.is_none() {
            return;
        }
        self.suppress_output_until = Some(now + AGENT_USER_ECHO_WINDOW);
        self.burst_first_at = None;
    }

    /// Record a real visible-text mutation received from the PTY.
    pub fn on_output(&mut self, now: Instant) {
        if self.active_agent.is_none() {
            return;
        }
        if self.suppress_output_until.is_some_and(|until| now < until) {
            return;
        }
        if self.osc_progress_active || self.title_spinner_active {
            return;
        }
        if self.active_until.is_some_and(|until| now < until) {
            self.active_until = Some(now + AGENT_IDLE_TIMEOUT);
            self.last_completion_explicit = false;
            return;
        }
        if self.startup_grace_until.is_some_and(|until| now < until) {
            return;
        }
        match self.burst_first_at {
            Some(first) if now.saturating_duration_since(first) <= AGENT_BURST_WINDOW => {
                if now.saturating_duration_since(first) >= AGENT_BURST_MIN_SPACING {
                    self.burst_first_at = None;
                    self.active_until = Some(now + AGENT_IDLE_TIMEOUT);
                    self.last_completion_explicit = false;
                }
            }
            _ => {
                self.burst_first_at = Some(now);
            }
        }
    }

    /// Whether the active AI agent is currently processing a chat request.
    pub fn is_processing(&self, now: Instant) -> bool {
        self.active_agent.is_some()
            && (self.osc_progress_active
                || self.title_spinner_active
                || self.active_until.is_some_and(|until| now < until))
    }

    /// Remaining duration until timeout-driven activity expires, when a UI
    /// wakeup timer is needed to clear the running indicator automatically.
    pub fn idle_timeout_remaining(&self, now: Instant) -> Option<Duration> {
        if self.active_agent.is_none() || self.osc_progress_active || self.title_spinner_active {
            return None;
        }
        self.active_until
            .and_then(|until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }
}

/// Filter out empty submits, single-character confirmation/menu keys (`y`, `n`,
/// `1`, `2`), and pure numeric picker selections so they don't overwrite the
/// real prompt/command sent to an agent.
fn is_meaningful_agent_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.chars().count() <= 1 {
        return false;
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    true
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

        // Claude Code with boilerplate title and no command sent shows plain
        // agent name (NOT the repo/folder name).
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["claude"]),
                title: "✳ Claude Code",
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Claude"
        );

        // Antigravity with repo-echoing OSC title ("Antigravity — macros") and
        // no command sent yet shows plain "Antigravity" (NOT "Antigravity · macros").
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["node", "/Users/dev/.local/antigravity-cli/index.js"]),
                title: "Antigravity — macros",
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Antigravity"
        );

        // Once a command/prompt is sent to Antigravity, it takes precedence over
        // OSC titles, CLI flags, and cwd!
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["node", "/Users/dev/.local/antigravity-cli/index.js"]),
                title: "Antigravity — macros",
                last_agent_command: Some("fix terminal naming for agents"),
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Antigravity · fix terminal naming for agents"
        );

        // Last command sent to Claude/Codex/Cursor overrides OSC titles & flags.
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["claude", "--resume"]),
                title: "✳ Old conversation title",
                last_agent_command: Some("add unit tests for spell-prog-mode"),
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Claude · add unit tests for spell-prog-mode"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["codex"]),
                last_agent_command: Some("/review"),
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Codex · /review"
        );
        assert_eq!(
            format_terminal_name(TerminalNameInput {
                launched_executable: "/bin/zsh",
                is_shell_launch: true,
                foreground_args: &vecs(&["cursor-agent"]),
                title: "Cursor Agent — macros",
                last_agent_command: Some("refactor buffer switcher"),
                cwd: Some(&cwd),
                ..Default::default()
            }),
            "Cursor · refactor buffer switcher"
        );

        // Antigravity with meaningful non-repo OSC task title still works before
        // any command is sent.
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
            "Gemini"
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

    #[test]
    fn agent_prompt_tracker_captures_typing_editing_paste_and_kitty_protocol() {
        let mut tracker = AgentPromptTracker::default();

        // While no agent is active (in plain zsh), input is ignored.
        assert!(!tracker.record_input_bytes(b"agy\r"));
        assert_eq!(tracker.last_command(), None);

        // Agent starts: normal typing + backspace + Ctrl+W + Enter.
        tracker.sync_agent(Some(AiAgent::Antigravity));
        assert!(!tracker.record_input_bytes(b"fixx\x7f the wrong\x17naming bug"));
        assert!(tracker.record_input_bytes(b"\r"));
        assert_eq!(tracker.last_command(), Some("fix the naming bug"));

        // Empty Enter or single-char confirmation ("y", "1") keeps previous command.
        assert!(!tracker.record_input_bytes(b"\r"));
        assert!(!tracker.record_input_bytes(b"y\r"));
        assert!(!tracker.record_input_bytes(b"1\r"));
        assert!(!tracker.record_input_bytes(b"12\r"));
        assert_eq!(tracker.last_command(), Some("fix the naming bug"));

        // Multiline prompt with Shift+Enter (Kitty CSI 13;2u) and Alt+Enter joins cleanly.
        assert!(!tracker.record_input_bytes(b"line one\x1b[13;2uline two\x1b\rline three"));
        assert!(tracker.record_input_bytes(b"\x1b[13;1:1u"));
        // Key release for Enter (:3) is ignored.
        assert!(!tracker.record_input_bytes(b"\x1b[13;1:3u"));
        assert_eq!(tracker.last_command(), Some("line one line two line three"));

        // Kitty Keyboard Protocol REPORT_ALL_KEYS + release events + associated text.
        assert!(tracker.record_input_bytes(
            b"\x1b[104;1:1;104u\x1b[104;1:3u\x1b[105;1:1;105u\x1b[105;1:3u\x1b[47;2:1;63u\x1b[13;1:1u"
        ));
        assert_eq!(tracker.last_command(), Some("hi?"));

        // Bracketed paste (direct API + raw CSI 200~/201~) does not submit until Enter.
        tracker.record_paste("paste\nmultiline prompt");
        assert_eq!(tracker.last_command(), Some("hi?"));
        assert!(tracker.record_input_bytes(b"\r"));
        assert_eq!(tracker.last_command(), Some("paste multiline prompt"));

        assert!(!tracker.record_input_bytes(b"\x1b[200~raw\npaste\x1b[201~"));
        assert_eq!(tracker.last_command(), Some("paste multiline prompt"));
        assert!(tracker.record_input_bytes(b"\r"));
        assert_eq!(tracker.last_command(), Some("raw paste"));

        // Cursor editing (Left arrow + insert) + Ctrl+C clears draft without clobbering last command.
        assert!(!tracker.record_input_bytes(b"aborted prompt\x03"));
        assert!(tracker.record_input_bytes(b"run git pull\x1b[D\x1b[D\x1b[D\x1b[D--rebase \r"));
        assert_eq!(tracker.last_command(), Some("run git --rebase pull"));

        // Exiting the agent back to shell clears tracked command.
        tracker.sync_agent(None);
        assert_eq!(tracker.last_command(), None);
    }

    #[test]
    fn detects_agent_from_running_shell_command_even_when_fg_argv_is_generic() {
        let input = TerminalNameInput {
            launched_executable: "/bin/zsh",
            is_shell_launch: true,
            foreground_args: &vecs(&["node", "/opt/internal/dist/main.js"]),
            last_command: Some("FOO=1 agy --model pro"),
            command_running: true,
            ..Default::default()
        };
        assert_eq!(detect_active_agent(&input), Some(AiAgent::Antigravity));
        assert_eq!(format_terminal_name(input), "Antigravity · --model pro");

        // Shell-script wrapper (`#!/bin/sh` invoking `agy`) is detected as Antigravity,
        // NOT mistaken for an idle interactive shell.
        let wrapper = TerminalNameInput {
            launched_executable: "/bin/zsh",
            is_shell_launch: true,
            foreground_args: &vecs(&["/bin/sh", "/Users/dev/.local/bin/agy", "--resume"]),
            command_running: true,
            ..Default::default()
        };
        assert_eq!(detect_active_agent(&wrapper), Some(AiAgent::Antigravity));
        assert_eq!(format_terminal_name(wrapper), "Antigravity · --resume");

        // Once back at the shell prompt, `last_command` must NOT keep it as an agent.
        let idle = TerminalNameInput {
            launched_executable: "/bin/zsh",
            is_shell_launch: true,
            foreground_args: &vecs(&["-zsh"]),
            last_command: Some("agy"),
            command_running: false,
            ..Default::default()
        };
        assert_eq!(detect_active_agent(&idle), None);
    }

    #[test]
    fn agent_activity_tracker_stays_idle_at_rest_and_animates_only_while_processing() {
        let t0 = Instant::now();
        let mut prompt = AgentPromptTracker::default();
        let mut activity = AgentActivityTracker::default();

        // 1. Agent starts up: welcome banner output during startup grace stays idle.
        prompt.sync_agent(Some(AiAgent::Antigravity));
        activity.sync_agent(Some(AiAgent::Antigravity), t0);
        assert!(!activity.is_processing(t0));
        activity.on_output(t0 + Duration::from_millis(100));
        activity.on_output(t0 + Duration::from_millis(400));
        assert!(!activity.is_processing(t0 + Duration::from_millis(400)));

        // 2. Idle after startup grace; typing, pasting, mouse, focus, resize echo stay idle.
        let t_idle = t0 + Duration::from_secs(3);
        assert!(!activity.is_processing(t_idle));
        let typing = prompt.record_input_bytes_detailed(b"explain titlebar");
        assert!(!typing.prompt_submitted);
        assert!(typing.had_non_submit_input);
        activity.on_user_input(typing, t_idle);
        activity.on_output(t_idle + Duration::from_millis(40));
        activity.on_output(t_idle + Duration::from_millis(200));
        assert!(!activity.is_processing(t_idle + Duration::from_millis(200)));

        activity.on_user_paste(t_idle + Duration::from_secs(1));
        activity.on_output(t_idle + Duration::from_millis(1_100));
        assert!(!activity.is_processing(t_idle + Duration::from_millis(1_100)));

        activity.on_local_interaction(t_idle + Duration::from_secs(2));
        activity.on_output(t_idle + Duration::from_millis(2_150));
        assert!(!activity.is_processing(t_idle + Duration::from_millis(2_150)));

        // A single stray redraw while idle (e.g. clock tick) does NOT trigger processing.
        activity.on_output(t_idle + Duration::from_secs(5));
        assert!(!activity.is_processing(t_idle + Duration::from_secs(5)));

        // 3. Submitting a prompt starts processing immediately, streaming extends it,
        //    and quiet timeout clears it cleanly once finished.
        let t_sub = t_idle + Duration::from_secs(10);
        let submit = prompt.record_input_bytes_detailed(b"\r");
        assert!(submit.prompt_submitted);
        assert!(submit.command_changed);
        activity.on_user_input(submit, t_sub);
        assert!(activity.is_processing(t_sub));
        assert!(activity.idle_timeout_remaining(t_sub).is_some());

        // Continuous spinner / streaming output keeps processing alive beyond 2s.
        activity.on_output(t_sub + Duration::from_millis(800));
        activity.on_output(t_sub + Duration::from_millis(1_600));
        activity.on_output(t_sub + Duration::from_millis(2_400));
        assert!(activity.is_processing(t_sub + Duration::from_millis(3_500)));

        // Once output stops for AGENT_IDLE_TIMEOUT, activity clears.
        let t_done = t_sub + Duration::from_millis(2_400) + AGENT_IDLE_TIMEOUT;
        assert!(!activity.is_processing(t_done));
        assert!(activity.idle_timeout_remaining(t_done).is_none());

        // 4. Re-submitting the exact same prompt still triggers processing.
        let t_repeat = t_done + Duration::from_secs(1);
        let repeat_type = prompt.record_input_bytes_detailed(b"explain titlebar");
        activity.on_user_input(repeat_type, t_repeat);
        let repeat_sub = prompt.record_input_bytes_detailed(b"\r");
        assert!(!repeat_sub.command_changed);
        assert!(repeat_sub.prompt_submitted);
        activity.on_user_input(repeat_sub, t_repeat + Duration::from_millis(50));
        assert!(activity.is_processing(t_repeat + Duration::from_millis(50)));

        // 5. BEL clears inferred processing immediately and ignores trailing redraw.
        let t_bell = t_repeat + Duration::from_millis(300);
        activity.on_bell(t_bell);
        assert!(!activity.is_processing(t_bell));
        activity.on_output(t_bell + Duration::from_millis(100));
        activity.on_output(t_bell + Duration::from_millis(300));
        assert!(!activity.is_processing(t_bell + Duration::from_millis(300)));

        // 6. Empty Enter does not flash dots, but allows immediate burst detection
        //    if the agent resumes streaming (e.g. approving a tool prompt).
        let t_approve = t_bell + Duration::from_secs(2);
        let empty = prompt.record_input_bytes_detailed(b"\r");
        assert!(empty.empty_or_short_submit);
        activity.on_user_input(empty, t_approve);
        assert!(!activity.is_processing(t_approve));
        activity.on_output(t_approve + Duration::from_millis(50));
        assert!(!activity.is_processing(t_approve + Duration::from_millis(50)));
        activity.on_output(t_approve + Duration::from_millis(250));
        assert!(activity.is_processing(t_approve + Duration::from_millis(250)));

        // 7. Explicit OSC 9;4 progress protocol overrides immediately and clears cleanly.
        let t_osc = t_approve + Duration::from_secs(5);
        activity.on_osc_progress(rustty::ProgressState::Indeterminate, t_osc);
        assert!(activity.is_processing(t_osc));
        assert!(activity.is_processing(t_osc + Duration::from_secs(60)));
        assert!(activity.idle_timeout_remaining(t_osc).is_none());

        activity.on_osc_progress(
            rustty::ProgressState::Hidden,
            t_osc + Duration::from_secs(61),
        );
        assert!(!activity.is_processing(t_osc + Duration::from_secs(61)));
        // Trailing prompt redraw right after OSC 9;4;0 does not re-arm activity.
        activity.on_output(t_osc + Duration::from_secs(61) + Duration::from_millis(50));
        activity.on_output(t_osc + Duration::from_secs(61) + Duration::from_millis(250));
        assert!(
            !activity.is_processing(t_osc + Duration::from_secs(61) + Duration::from_millis(250))
        );

        // Paused (OSC 9;4;4) and Error (OSC 9;4;2) also clear processing.
        activity.on_osc_progress(
            rustty::ProgressState::Normal(40),
            t_osc + Duration::from_secs(70),
        );
        assert!(activity.is_processing(t_osc + Duration::from_secs(70)));
        activity.on_osc_progress(
            rustty::ProgressState::Paused(Some(40)),
            t_osc + Duration::from_secs(71),
        );
        assert!(!activity.is_processing(t_osc + Duration::from_secs(71)));

        // 8. OSC 0/2 title spinner activates and transition to idle glyph clears immediately.
        let t_title = t_osc + Duration::from_secs(80);
        activity.on_title_changed("⠂ Antigravity — macros", t_title);
        assert!(activity.is_processing(t_title));
        activity.on_title_changed("Antigravity — macros", t_title + Duration::from_secs(1));
        assert!(!activity.is_processing(t_title + Duration::from_secs(1)));

        // Claude Code idle marker `✳` clears inferred activity immediately.
        activity.sync_agent(Some(AiAgent::Claude), t_title + Duration::from_secs(5));
        activity.on_title_changed("⠋ Fix tests", t_title + Duration::from_secs(6));
        assert!(activity.is_processing(t_title + Duration::from_secs(6)));
        activity.on_title_changed("✳ Fix tests", t_title + Duration::from_secs(7));
        assert!(!activity.is_processing(t_title + Duration::from_secs(7)));

        // Gemini CLI `✦` working star vs `◇` ready diamond.
        activity.sync_agent(Some(AiAgent::Gemini), t_title + Duration::from_secs(10));
        activity.on_title_changed("✦ Working (macros)", t_title + Duration::from_secs(11));
        assert!(activity.is_processing(t_title + Duration::from_secs(11)));
        activity.on_title_changed("◇ Ready (macros)", t_title + Duration::from_secs(12));
        assert!(!activity.is_processing(t_title + Duration::from_secs(12)));

        // Exiting back to shell clears everything.
        activity.sync_agent(None, t_title + Duration::from_secs(15));
        assert!(!activity.is_processing(t_title + Duration::from_secs(15)));
    }

    #[test]
    fn detects_installed_coding_agents_in_order_and_skips_gui_cursor() {
        let installed = detect_installed_agents_with(|exe| match exe {
            "claude" | "agy" | "antigravity" | "codex" | "cursor" | "aider" => {
                Some(std::path::PathBuf::from(format!("/usr/local/bin/{exe}")))
            }
            _ => None,
        });
        assert_eq!(
            installed,
            vec![
                (AiAgent::Claude, "claude".to_string()),
                (AiAgent::Antigravity, "agy".to_string()),
                (AiAgent::Codex, "codex".to_string()),
                (AiAgent::Aider, "aider".to_string()),
            ]
        );

        // Falls back to `antigravity` when `agy` isn't present, and detects `cursor-agent`.
        let fallback = detect_installed_agents_with(|exe| match exe {
            "antigravity" | "cursor-agent" => {
                Some(std::path::PathBuf::from(format!("/opt/bin/{exe}")))
            }
            _ => None,
        });
        assert_eq!(
            fallback,
            vec![
                (AiAgent::Antigravity, "antigravity".to_string()),
                (AiAgent::Cursor, "cursor-agent".to_string()),
            ]
        );

        assert_eq!(detect_agent_from_program("claude"), Some(AiAgent::Claude));
        assert_eq!(
            detect_agent_from_program("/opt/homebrew/bin/agy"),
            Some(AiAgent::Antigravity)
        );
        assert_eq!(detect_agent_from_program("htop"), None);
    }

    #[test]
    fn agent_activity_distinguishes_explicit_completion_from_quiet_timeout() {
        let t0 = Instant::now();
        let mut activity = AgentActivityTracker::default();
        activity.sync_agent(Some(AiAgent::Claude), t0);

        // Heuristic burst activity that merely times out after AGENT_IDLE_TIMEOUT
        // must NOT report an explicit completion signal.
        let t_burst = t0 + AGENT_STARTUP_GRACE + Duration::from_millis(100);
        activity.on_output(t_burst);
        activity.on_output(t_burst + AGENT_BURST_MIN_SPACING + Duration::from_millis(10));
        assert!(activity.is_processing(t_burst + Duration::from_millis(200)));
        assert!(!activity.is_processing(t_burst + AGENT_IDLE_TIMEOUT + Duration::from_secs(1)));
        assert!(!activity.take_explicit_completion());

        // Explicit OSC 9;4 completion sets explicit completion once.
        let t_osc = t_burst + Duration::from_secs(5);
        activity.on_osc_progress(rustty::ProgressState::Indeterminate, t_osc);
        activity.on_osc_progress(
            rustty::ProgressState::Hidden,
            t_osc + Duration::from_secs(1),
        );
        assert!(activity.take_explicit_completion());
        assert!(!activity.take_explicit_completion());

        // Title spinner → idle title sets explicit completion.
        let t_title = t_osc + Duration::from_secs(5);
        activity.on_title_changed("⠋ Working", t_title);
        activity.on_title_changed("✳ Done", t_title + Duration::from_secs(1));
        assert!(activity.take_explicit_completion());

        // BEL while processing sets explicit completion.
        let t_bell = t_title + Duration::from_secs(5);
        activity.on_title_changed("⠋ Working", t_bell);
        activity.on_bell(t_bell + Duration::from_secs(1));
        assert!(activity.take_explicit_completion());

        // Already-idle OSC 9;4;0, idle title refresh, or BEL must NOT arm
        // explicit completion.
        let t_idle = t_bell + Duration::from_secs(5);
        activity.on_osc_progress(rustty::ProgressState::Hidden, t_idle);
        assert!(!activity.take_explicit_completion());
        activity.on_title_changed("✳ Claude Code", t_idle + Duration::from_secs(1));
        assert!(!activity.take_explicit_completion());
        activity.on_bell(t_idle + Duration::from_secs(2));
        assert!(!activity.take_explicit_completion());
    }

    #[test]
    fn interactive_tui_command_detection() {
        assert!(is_interactive_tui_command("nvim src/main.rs"));
        assert!(is_interactive_tui_command(
            "env TERM=xterm-256color less /tmp/log"
        ));
        assert!(is_interactive_tui_command("FOO=1 exec ssh prod-box"));
        assert!(is_interactive_tui_command("htop"));
        assert!(is_interactive_tui_command("lazygit"));
        assert!(is_interactive_tui_command("tmux attach"));
        assert!(is_interactive_tui_command("man cargo"));
        assert!(!is_interactive_tui_command("cargo test --workspace"));
        assert!(!is_interactive_tui_command("python3 train.py"));
        assert!(!is_interactive_tui_command("git push origin main"));
        assert!(!is_interactive_tui_command("make -j8"));
        assert!(!is_interactive_tui_command(""));
    }
}
