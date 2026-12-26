//! Ghostty/Swiftty-inspired zero-config shell integration injector for `zsh`, `bash`, and `fish`.
//!
//! Materializes lightweight bootstrap scripts into a private temp/cache directory without modifying
//! user dotfiles, installing `OSC 7` (current working directory) and `OSC 133` (semantic prompt
//! start/command/exit-code marks) hooks while preserving the user's own shell rc files.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::ShellCommand;

/// Supported interactive shells for automatic OSC 7 + OSC 133 shell integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
}

pub struct ShellIntegration;

impl ShellIntegration {
    /// Detects the shell kind from an executable path (e.g. `"/bin/zsh"` -> `Some(ShellKind::Zsh)`).
    pub fn detect_shell(executable: &str) -> Option<ShellKind> {
        let name = Path::new(executable)
            .file_name()
            .and_then(|s| s.to_str())?
            .to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        if name == "zsh" || name.starts_with("zsh-") {
            Some(ShellKind::Zsh)
        } else if name == "bash" || name.starts_with("bash-") {
            Some(ShellKind::Bash)
        } else if name == "fish" || name.starts_with("fish-") {
            Some(ShellKind::Fish)
        } else {
            None
        }
    }

    /// Returns a modified [`ShellCommand`] with automatic OSC 7 / OSC 133 hooks injected for
    /// `zsh`, `bash`, or `fish`. Non-interactive commands (`-c`) and unsupported shells are
    /// returned unchanged.
    pub fn apply(command: ShellCommand, base_directory: Option<&Path>) -> ShellCommand {
        if command.arguments.iter().any(|a| a == "-c") {
            return command;
        }
        let Some(kind) = Self::detect_shell(&command.executable) else {
            return command;
        };

        let root = base_directory
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::default_cache_dir);

        let applied = match kind {
            ShellKind::Zsh => Self::apply_zsh(&command, &root),
            ShellKind::Bash => Self::apply_bash(&command, &root),
            ShellKind::Fish => Self::apply_fish(&command, &root),
        };
        applied.unwrap_or(command)
    }

    /// Returns the raw integration hook snippet for `kind`.
    pub const fn script_source(kind: ShellKind) -> &'static str {
        match kind {
            ShellKind::Zsh => ZSH_HOOK_SCRIPT,
            ShellKind::Bash => BASH_HOOK_SCRIPT,
            ShellKind::Fish => FISH_HOOK_SCRIPT,
        }
    }

    fn default_cache_dir() -> PathBuf {
        #[cfg(unix)]
        let suffix = {
            // SAFETY: `getuid` has no preconditions and always returns the caller's real UID.
            let uid = unsafe { libc::getuid() };
            format!("rustty-shell-integration-{uid}")
        };
        #[cfg(not(unix))]
        let suffix = "rustty-shell-integration".to_string();

        std::env::temp_dir().join(suffix)
    }

    fn apply_zsh(command: &ShellCommand, root: &Path) -> std::io::Result<ShellCommand> {
        let zdotdir = root.join("zsh");
        fs::create_dir_all(&zdotdir)?;

        fs::write(zdotdir.join(".zshenv"), ZSH_ENV_SHIM)?;
        fs::write(zdotdir.join(".zprofile"), ZSH_PROFILE_SHIM)?;
        fs::write(
            zdotdir.join(".zshrc"),
            format!("{ZSH_RC_SHIM}\n{ZSH_HOOK_SCRIPT}"),
        )?;
        fs::write(zdotdir.join(".zlogin"), ZSH_LOGIN_SHIM)?;

        let mut updated = command.clone();
        let orig_zdotdir = command
            .environment
            .get("ZDOTDIR")
            .cloned()
            .or_else(|| std::env::var("ZDOTDIR").ok())
            .unwrap_or_default();
        updated
            .environment
            .insert("RUSTTY_ORIG_ZDOTDIR".to_string(), orig_zdotdir);
        updated
            .environment
            .insert("RUSTTY_SHELL_INTEGRATION".to_string(), "1".to_string());
        updated.environment.insert(
            "ZDOTDIR".to_string(),
            zdotdir.to_string_lossy().into_owned(),
        );
        Ok(updated)
    }

    fn apply_bash(command: &ShellCommand, root: &Path) -> std::io::Result<ShellCommand> {
        let bash_dir = root.join("bash");
        fs::create_dir_all(&bash_dir)?;
        let rc_file = bash_dir.join("rustty.bashrc");
        fs::write(&rc_file, BASH_HOOK_SCRIPT)?;

        let mut updated = command.clone();
        updated
            .environment
            .insert("RUSTTY_SHELL_INTEGRATION".to_string(), "1".to_string());
        let mut args: Vec<String> = updated
            .arguments
            .into_iter()
            .filter(|a| a != "-l" && a != "--login")
            .collect();
        args.insert(0, rc_file.to_string_lossy().into_owned());
        args.insert(0, "--rcfile".to_string());
        updated.arguments = args;
        Ok(updated)
    }

    fn apply_fish(command: &ShellCommand, root: &Path) -> std::io::Result<ShellCommand> {
        let data_root = root.join("fish");
        let conf_dir = data_root.join("fish").join("vendor_conf.d");
        fs::create_dir_all(&conf_dir)?;
        fs::write(conf_dir.join("rustty-integration.fish"), FISH_HOOK_SCRIPT)?;

        let mut updated = command.clone();
        updated
            .environment
            .insert("RUSTTY_SHELL_INTEGRATION".to_string(), "1".to_string());
        let existing = command
            .environment
            .get("XDG_DATA_DIRS")
            .cloned()
            .or_else(|| std::env::var("XDG_DATA_DIRS").ok())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
        updated.environment.insert(
            "XDG_DATA_DIRS".to_string(),
            format!("{}:{existing}", data_root.to_string_lossy()),
        );
        Ok(updated)
    }
}

const ZSH_ENV_SHIM: &str = r#"# Rustty automatic zsh integration (.zshenv shim)
_rustty_user_zdotdir="${RUSTTY_ORIG_ZDOTDIR:-$HOME}"
if [[ -f "$_rustty_user_zdotdir/.zshenv" ]]; then
  ZDOTDIR="$_rustty_user_zdotdir" builtin source "$_rustty_user_zdotdir/.zshenv"
fi
"#;

const ZSH_PROFILE_SHIM: &str = r#"_rustty_user_zdotdir="${RUSTTY_ORIG_ZDOTDIR:-$HOME}"
if [[ -f "$_rustty_user_zdotdir/.zprofile" ]]; then
  ZDOTDIR="$_rustty_user_zdotdir" builtin source "$_rustty_user_zdotdir/.zprofile"
fi
"#;

const ZSH_LOGIN_SHIM: &str = r#"_rustty_user_zdotdir="${RUSTTY_ORIG_ZDOTDIR:-$HOME}"
if [[ -f "$_rustty_user_zdotdir/.zlogin" ]]; then
  ZDOTDIR="$_rustty_user_zdotdir" builtin source "$_rustty_user_zdotdir/.zlogin"
fi
"#;

const ZSH_RC_SHIM: &str = r#"# Restore user's ZDOTDIR before sourcing their .zshrc
_rustty_user_zdotdir="${RUSTTY_ORIG_ZDOTDIR:-$HOME}"
if [[ -n "${RUSTTY_ORIG_ZDOTDIR:-}" ]]; then
  export ZDOTDIR="$RUSTTY_ORIG_ZDOTDIR"
else
  unset ZDOTDIR
fi
unset RUSTTY_ORIG_ZDOTDIR
if [[ -f "$_rustty_user_zdotdir/.zshrc" ]]; then
  builtin source "$_rustty_user_zdotdir/.zshrc"
fi
"#;

const ZSH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) integration for zsh
if [[ -z "${_RUSTTY_ZSH_HOOKED:-}" ]]; then
  _RUSTTY_ZSH_HOOKED=1
  _rustty_cmd_running=0

  _rustty_precmd() {
    local exit_code=$?
    if (( _rustty_cmd_running )); then
      builtin printf '\e]133;D;%d\a' "$exit_code"
      _rustty_cmd_running=0
    fi
    builtin printf '\e]7;file://%s%s\a' "${HOST:-localhost}" "$PWD"
    builtin printf '\e]133;A\a'
  }

  _rustty_preexec() {
    _rustty_cmd_running=1
    local _rustty_cmd="${1//\\/\\\\}"
    _rustty_cmd="${_rustty_cmd//;/\\x3b}"
    _rustty_cmd="${_rustty_cmd//[$'\r\n\e\a']/ }"
    if [[ -n "$_rustty_cmd" ]]; then
      builtin printf '\e]633;E;%s\a' "$_rustty_cmd"
    fi
    builtin printf '\e]133;C\a'
  }

  autoload -Uz add-zsh-hook
  add-zsh-hook precmd _rustty_precmd
  add-zsh-hook preexec _rustty_preexec
fi
"#;

const BASH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) integration for bash
[[ -f /etc/profile ]] && source /etc/profile
if [[ -f "$HOME/.bash_profile" ]]; then
  source "$HOME/.bash_profile"
elif [[ -f "$HOME/.bashrc" ]]; then
  source "$HOME/.bashrc"
fi

if [[ -z "${_RUSTTY_BASH_HOOKED:-}" ]]; then
  _RUSTTY_BASH_HOOKED=1
  _rustty_initialized=0
  _rustty_last_histcmd=""

  _rustty_prompt_command() {
    local exit_code=$?
    if [[ "$_rustty_initialized" == "1" ]]; then
      printf '\033]133;D;%d\007' "$exit_code"
      if [[ -n "${HISTCMD:-}" && "$HISTCMD" != "$_rustty_last_histcmd" ]]; then
        local _rustty_cmd
        _rustty_cmd=$(fc -ln -1 2>/dev/null)
        _rustty_cmd="${_rustty_cmd#"${_rustty_cmd%%[![:space:]]*}"}"
        _rustty_cmd="${_rustty_cmd//\\/\\\\}"
        _rustty_cmd="${_rustty_cmd//;/\\x3b}"
        _rustty_cmd="${_rustty_cmd//[$'\r\n\e\a']/ }"
        if [[ -n "$_rustty_cmd" ]]; then
          printf '\033]633;E;%s\007' "$_rustty_cmd"
        fi
      fi
    else
      _rustty_initialized=1
    fi
    _rustty_last_histcmd="${HISTCMD:-}"
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
    printf '\033]133;A\007'
  }

  PS0="${PS0:-}\033]133;C\007"
  if [[ -n "${PROMPT_COMMAND:-}" ]]; then
    PROMPT_COMMAND="_rustty_prompt_command; $PROMPT_COMMAND"
  else
    PROMPT_COMMAND="_rustty_prompt_command"
  fi
fi
"#;

const FISH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) integration for fish
if status is-interactive; and not set -q _RUSTTY_FISH_HOOKED
  set -g _RUSTTY_FISH_HOOKED 1

  function _rustty_prompt --on-event fish_prompt
    printf '\e]7;file://%s%s\a' (hostname) "$PWD"
    printf '\e]133;A\a'
  end

  function _rustty_preexec --on-event fish_preexec
    set -l _rustty_cmd (string replace -a '\\' '\\\\' -- "$argv")
    set _rustty_cmd (string replace -a ';' '\x3b' -- "$_rustty_cmd")
    set _rustty_cmd (string replace -ra '[\r\n\e\a]+' ' ' -- "$_rustty_cmd")
    if test -n "$_rustty_cmd"
      printf '\e]633;E;%s\a' "$_rustty_cmd"
    end
    printf '\e]133;C\a'
  end

  function _rustty_postexec --on-event fish_postexec
    printf '\e]133;D;%d\a' "$status"
  end
end
"#;
