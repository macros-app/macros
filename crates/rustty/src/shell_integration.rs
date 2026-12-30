//! Ghostty/Swiftty-inspired zero-config shell integration injector for `zsh`, `bash`, `fish`,
//! PowerShell (`pwsh` / `powershell`), and Nushell (`nu`).
//!
//! Materializes lightweight bootstrap scripts into a private temp/cache directory without modifying
//! user dotfiles, installing:
//! - `OSC 7` (current working directory + hostname)
//! - `OSC 133;A/B/C/D` (semantic prompt start, prompt end / editable input start, command execute,
//!   command exit code)
//! - `OSC 633;E` (executed command line) & `OSC 633;P;Env=...` (active project/toolchain env)
//! - `OSC 51;E;...` Macros helper commands (`m`, `mdiff`, `mgit`, `mdired`, `mhex`) when
//!   `INSIDE_MACROS` is set, plus safe `ssh` `TERM` fallback for custom `TERM` values.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::config::ShellCommand;

/// Supported interactive shells for automatic shell integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
    PowerShell,
    Nushell,
}

pub struct ShellIntegration;

impl ShellIntegration {
    /// Detects the shell kind from an executable path (e.g. `"/bin/zsh"` -> `Some(ShellKind::Zsh)`,
    /// `"pwsh.exe"` -> `Some(ShellKind::PowerShell)`, `"/opt/homebrew/bin/nu"` -> `Some(ShellKind::Nushell)`).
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
        } else if name == "pwsh"
            || name.starts_with("pwsh-")
            || name == "powershell"
            || name.starts_with("powershell-")
        {
            Some(ShellKind::PowerShell)
        } else if name == "nu" || name.starts_with("nu-") {
            Some(ShellKind::Nushell)
        } else {
            None
        }
    }

    /// Returns a modified [`ShellCommand`] with automatic shell integration hooks injected for
    /// `zsh`, `bash`, `fish`, PowerShell, or Nushell. Non-interactive commands (`-c` / `-Command` /
    /// `/C`) and unsupported shells are returned unchanged.
    pub fn apply(command: ShellCommand, base_directory: Option<&Path>) -> ShellCommand {
        if command.arguments.iter().any(|a| {
            let lower = a.to_ascii_lowercase();
            lower == "-c" || lower == "/c" || lower == "-command" || lower == "-file"
        }) {
            return command;
        }
        let Some(kind) = Self::detect_shell(&command.executable) else {
            return command;
        };

        let root = base_directory
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::default_cache_dir);

        let applied = Self::ensure_private_dir(&root).and_then(|()| match kind {
            ShellKind::Zsh => Self::apply_zsh(&command, &root),
            ShellKind::Bash => Self::apply_bash(&command, &root),
            ShellKind::Fish => Self::apply_fish(&command, &root),
            ShellKind::PowerShell => Self::apply_powershell(&command, &root),
            ShellKind::Nushell => Self::apply_nushell(&command, &root),
        });
        applied.unwrap_or(command)
    }

    /// Returns the raw integration hook snippet for `kind`.
    pub const fn script_source(kind: ShellKind) -> &'static str {
        match kind {
            ShellKind::Zsh => ZSH_HOOK_SCRIPT,
            ShellKind::Bash => BASH_HOOK_SCRIPT,
            ShellKind::Fish => FISH_HOOK_SCRIPT,
            ShellKind::PowerShell => PWSH_HOOK_SCRIPT,
            ShellKind::Nushell => NU_HOOK_SCRIPT,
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

    /// Creates `dir` as a private directory (`0700` on Unix). A pre-existing
    /// entry is refused unless it is a real directory owned by this user — a
    /// symlink or another user's directory fails closed — and it is tightened
    /// to `0700` either way. `create_dir` (not `create_dir_all`) is used so a
    /// missing parent or a planted symlinked component is an error, never
    /// something we write through.
    fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            // SAFETY: `getuid` has no preconditions and always returns the caller's real UID.
            let uid = unsafe { libc::getuid() };
            match fs::create_dir(dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(dir)?;
                    if !meta.is_dir() || meta.uid() != uid {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            format!(
                                "{} is not a private directory owned by this user",
                                dir.display()
                            ),
                        ));
                    }
                }
                Err(e) => return Err(e),
            }
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            Ok(())
        }
        #[cfg(not(unix))]
        fs::create_dir_all(dir)
    }

    /// Writes `contents` to `path` privately and without following symlinks:
    /// a `create_new` (`O_EXCL`) `0600` temp file in the same directory —
    /// which is private, so no other user can guess or race the name —
    /// renamed over the target. `rename` replaces any pre-existing entry
    /// (including a planted symlink) instead of writing through it.
    fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
        let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("shim");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = path.with_file_name(format!(".{stem}.{}-{nanos}.tmp", std::process::id()));

        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        let result = file
            .write_all(contents.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        match result {
            Ok(()) => fs::rename(&tmp, path),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    fn apply_zsh(command: &ShellCommand, root: &Path) -> std::io::Result<ShellCommand> {
        let zdotdir = root.join("zsh");
        Self::ensure_private_dir(&zdotdir)?;

        Self::write_private(&zdotdir.join(".zshenv"), ZSH_ENV_SHIM)?;
        Self::write_private(&zdotdir.join(".zprofile"), ZSH_PROFILE_SHIM)?;
        Self::write_private(
            &zdotdir.join(".zshrc"),
            &format!("{ZSH_RC_SHIM}\n{ZSH_HOOK_SCRIPT}"),
        )?;
        Self::write_private(&zdotdir.join(".zlogin"), ZSH_LOGIN_SHIM)?;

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
        Self::ensure_private_dir(&bash_dir)?;
        let rc_file = bash_dir.join("rustty.bashrc");
        Self::write_private(&rc_file, BASH_HOOK_SCRIPT)?;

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
        Self::ensure_private_dir(&data_root)?;
        Self::ensure_private_dir(&data_root.join("fish"))?;
        Self::ensure_private_dir(&conf_dir)?;
        Self::write_private(&conf_dir.join("rustty-integration.fish"), FISH_HOOK_SCRIPT)?;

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

    fn apply_powershell(command: &ShellCommand, root: &Path) -> std::io::Result<ShellCommand> {
        let pwsh_dir = root.join("pwsh");
        Self::ensure_private_dir(&pwsh_dir)?;
        let script_file = pwsh_dir.join("rustty-integration.ps1");
        Self::write_private(&script_file, PWSH_HOOK_SCRIPT)?;

        let mut updated = command.clone();
        updated
            .environment
            .insert("RUSTTY_SHELL_INTEGRATION".to_string(), "1".to_string());
        let escaped_path = script_file.to_string_lossy().replace('\'', "''");
        let mut args: Vec<String> = updated
            .arguments
            .into_iter()
            .filter(|a| a != "-l" && a != "--login")
            .collect();
        args.push("-NoExit".to_string());
        args.push("-Command".to_string());
        args.push(format!(". '{escaped_path}'"));
        updated.arguments = args;
        Ok(updated)
    }

    fn apply_nushell(command: &ShellCommand, root: &Path) -> std::io::Result<ShellCommand> {
        let nu_dir = root.join("nu");
        Self::ensure_private_dir(&nu_dir)?;
        let script_file = nu_dir.join("rustty-integration.nu");
        Self::write_private(&script_file, NU_HOOK_SCRIPT)?;

        let mut updated = command.clone();
        updated
            .environment
            .insert("RUSTTY_SHELL_INTEGRATION".to_string(), "1".to_string());
        let escaped_path = script_file
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let mut args = updated.arguments;
        args.push("--execute".to_string());
        args.push(format!("source \"{escaped_path}\""));
        updated.arguments = args;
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

const ZSH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) + OSC 633 (Cmd/Env) + OSC 51 (Macros) for zsh
if [[ -z "${_RUSTTY_ZSH_HOOKED:-}" ]]; then
  _RUSTTY_ZSH_HOOKED=1
  _rustty_cmd_running=0
  _rustty_last_env="__unset__"

  _rustty_escape_osc() {
    local _v="${1//\\/\\\\}"
    _v="${_v//;/\\x3b}"
    _v="${_v//[$'\r\n\e\a']/ }"
    REPLY="$_v"
  }

  _rustty_report_env() {
    local _parts=()
    if [[ -n "${VIRTUAL_ENV:-}" ]]; then
      _parts+=("venv:${VIRTUAL_ENV:t}")
    fi
    if [[ -n "${CONDA_DEFAULT_ENV:-}" ]]; then
      _parts+=("conda:${CONDA_DEFAULT_ENV}")
    fi
    if [[ -n "${IN_NIX_SHELL:-}" ]]; then
      _parts+=("nix")
    fi
    if [[ -n "${DIRENV_DIR:-}" ]]; then
      _parts+=("direnv")
    fi
    local _label="${(j: · :)_parts}"
    local _sig="${_label}|${VIRTUAL_ENV:-}|${CONDA_PREFIX:-}|${CONDA_DEFAULT_ENV:-}|${IN_NIX_SHELL:-}|${DIRENV_DIR:-}"
    if [[ "$_sig" == "$_rustty_last_env" ]]; then
      return
    fi
    _rustty_last_env="$_sig"
    if [[ -z "$_label" ]]; then
      builtin printf '\e]633;P;EnvReset=1\a'
      return
    fi
    _rustty_escape_osc "$_label"
    builtin printf '\e]633;P;Env=%s\a' "$REPLY"
    _rustty_escape_osc "${VIRTUAL_ENV:-}"
    builtin printf '\e]633;P;EnvVar=VIRTUAL_ENV=%s\a' "$REPLY"
    _rustty_escape_osc "${CONDA_PREFIX:-}"
    builtin printf '\e]633;P;EnvVar=CONDA_PREFIX=%s\a' "$REPLY"
    _rustty_escape_osc "${CONDA_DEFAULT_ENV:-}"
    builtin printf '\e]633;P;EnvVar=CONDA_DEFAULT_ENV=%s\a' "$REPLY"
    _rustty_escape_osc "${IN_NIX_SHELL:-}"
    builtin printf '\e]633;P;EnvVar=IN_NIX_SHELL=%s\a' "$REPLY"
    _rustty_escape_osc "${DIRENV_DIR:-}"
    builtin printf '\e]633;P;EnvVar=DIRENV_DIR=%s\a' "$REPLY"
  }

  _rustty_precmd() {
    local exit_code=$?
    if (( _rustty_cmd_running )); then
      builtin printf '\e]133;D;%d\a' "$exit_code"
      _rustty_cmd_running=0
    fi
    builtin printf '\e]7;file://%s%s\a' "${HOST:-localhost}" "$PWD"
    _rustty_report_env
    if [[ "$PS1" != *'133;B'* ]]; then
      PS1="${PS1}%{"$'\e]133;B\a'"%}"
    fi
    builtin printf '\e]133;A\a'
  }

  _rustty_preexec() {
    _rustty_cmd_running=1
    _rustty_escape_osc "$1"
    if [[ -n "$REPLY" ]]; then
      builtin printf '\e]633;E;%s\a' "$REPLY"
    fi
    builtin printf '\e]133;C\a'
  }

  autoload -Uz add-zsh-hook
  add-zsh-hook precmd _rustty_precmd
  add-zsh-hook preexec _rustty_preexec

  if [[ -n "${INSIDE_MACROS:-}" ]]; then
    _macros_osc51() {
      local _verb="$1"; shift
      local _payload="$_verb" _arg
      for _arg in "$@"; do
        _rustty_escape_osc "$_arg"
        _payload="${_payload};${REPLY}"
      done
      builtin printf '\e]51;E;%s\a' "$_payload"
    }
    if ! (( $+commands[m] || $+functions[m] || $+aliases[m] )); then
      m() { _macros_osc51 find-file "$@"; }
    fi
    if ! (( $+commands[mdiff] || $+functions[mdiff] || $+aliases[mdiff] )); then
      mdiff() { _macros_osc51 ediff "$@"; }
    fi
    if ! (( $+commands[mgit] || $+functions[mgit] || $+aliases[mgit] )); then
      mgit() { _macros_osc51 magit "${1:-$PWD}"; }
    fi
    if ! (( $+commands[mdired] || $+functions[mdired] || $+aliases[mdired] )); then
      mdired() { _macros_osc51 dired "${1:-$PWD}"; }
    fi
    if ! (( $+commands[mhex] || $+functions[mhex] || $+aliases[mhex] )); then
      mhex() { _macros_osc51 hex "$@"; }
    fi
    if ! (( $+functions[ssh] || $+aliases[ssh] )); then
      ssh() {
        case "${TERM:-}" in
          xterm*|screen*|tmux*|vt*|dumb|linux|rxvt*) command ssh "$@" ;;
          *) TERM=xterm-256color command ssh "$@" ;;
        esac
      }
    fi
  fi
fi
"#;

const BASH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) + OSC 633 (Cmd/Env) + OSC 51 (Macros) for bash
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
  _rustty_last_env="__unset__"

  _rustty_escape_osc() {
    local _v="${1//\\/\\\\}"
    _v="${_v//;/\\x3b}"
    _v="${_v//[$'\r\n\e\a']/ }"
    _RUSTTY_ESC="$_v"
  }

  _rustty_report_env() {
    local _label=""
    if [[ -n "${VIRTUAL_ENV:-}" ]]; then
      _label="venv:${VIRTUAL_ENV##*/}"
    fi
    if [[ -n "${CONDA_DEFAULT_ENV:-}" ]]; then
      _label="${_label:+${_label} · }conda:${CONDA_DEFAULT_ENV}"
    fi
    if [[ -n "${IN_NIX_SHELL:-}" ]]; then
      _label="${_label:+${_label} · }nix"
    fi
    if [[ -n "${DIRENV_DIR:-}" ]]; then
      _label="${_label:+${_label} · }direnv"
    fi
    local _sig="${_label}|${VIRTUAL_ENV:-}|${CONDA_PREFIX:-}|${CONDA_DEFAULT_ENV:-}|${IN_NIX_SHELL:-}|${DIRENV_DIR:-}"
    if [[ "$_sig" == "$_rustty_last_env" ]]; then
      return
    fi
    _rustty_last_env="$_sig"
    if [[ -z "$_label" ]]; then
      printf '\033]633;P;EnvReset=1\007'
      return
    fi
    _rustty_escape_osc "$_label"
    printf '\033]633;P;Env=%s\007' "$_RUSTTY_ESC"
    _rustty_escape_osc "${VIRTUAL_ENV:-}"
    printf '\033]633;P;EnvVar=VIRTUAL_ENV=%s\007' "$_RUSTTY_ESC"
    _rustty_escape_osc "${CONDA_PREFIX:-}"
    printf '\033]633;P;EnvVar=CONDA_PREFIX=%s\007' "$_RUSTTY_ESC"
    _rustty_escape_osc "${CONDA_DEFAULT_ENV:-}"
    printf '\033]633;P;EnvVar=CONDA_DEFAULT_ENV=%s\007' "$_RUSTTY_ESC"
    _rustty_escape_osc "${IN_NIX_SHELL:-}"
    printf '\033]633;P;EnvVar=IN_NIX_SHELL=%s\007' "$_RUSTTY_ESC"
    _rustty_escape_osc "${DIRENV_DIR:-}"
    printf '\033]633;P;EnvVar=DIRENV_DIR=%s\007' "$_RUSTTY_ESC"
  }

  _rustty_prompt_command() {
    local exit_code=$?
    if [[ "$_rustty_initialized" == "1" ]]; then
      printf '\033]133;D;%d\007' "$exit_code"
      if [[ -n "${HISTCMD:-}" && "$HISTCMD" != "$_rustty_last_histcmd" ]]; then
        local _rustty_cmd
        _rustty_cmd=$(fc -ln -1 2>/dev/null)
        _rustty_cmd="${_rustty_cmd#"${_rustty_cmd%%[![:space:]]*}"}"
        _rustty_escape_osc "$_rustty_cmd"
        if [[ -n "$_RUSTTY_ESC" ]]; then
          printf '\033]633;E;%s\007' "$_RUSTTY_ESC"
        fi
      fi
    else
      _rustty_initialized=1
    fi
    _rustty_last_histcmd="${HISTCMD:-}"
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
    _rustty_report_env
    if [[ "${PS1:-}" != *'133;B'* ]]; then
      PS1="${PS1:-}\[\033]133;B\007\]"
    fi
    printf '\033]133;A\007'
  }

  PS0="${PS0:-}\033]133;C\007"
  if [[ -n "${PROMPT_COMMAND:-}" ]]; then
    PROMPT_COMMAND="_rustty_prompt_command; $PROMPT_COMMAND"
  else
    PROMPT_COMMAND="_rustty_prompt_command"
  fi

  if [[ -n "${INSIDE_MACROS:-}" ]]; then
    _macros_osc51() {
      local _verb="$1"; shift
      local _payload="$_verb" _arg
      for _arg in "$@"; do
        _rustty_escape_osc "$_arg"
        _payload="${_payload};${_RUSTTY_ESC}"
      done
      printf '\033]51;E;%s\007' "$_payload"
    }
    type m >/dev/null 2>&1 || m() { _macros_osc51 find-file "$@"; }
    type mdiff >/dev/null 2>&1 || mdiff() { _macros_osc51 ediff "$@"; }
    type mgit >/dev/null 2>&1 || mgit() { _macros_osc51 magit "${1:-$PWD}"; }
    type mdired >/dev/null 2>&1 || mdired() { _macros_osc51 dired "${1:-$PWD}"; }
    type mhex >/dev/null 2>&1 || mhex() { _macros_osc51 hex "$@"; }
    if ! declare -F ssh >/dev/null 2>&1 && ! alias ssh >/dev/null 2>&1; then
      ssh() {
        case "${TERM:-}" in
          xterm*|screen*|tmux*|vt*|dumb|linux|rxvt*) command ssh "$@" ;;
          *) TERM=xterm-256color command ssh "$@" ;;
        esac
      }
    fi
  fi
fi
"#;

const FISH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) + OSC 633 (Cmd/Env) + OSC 51 (Macros) for fish
if status is-interactive; and not set -q _RUSTTY_FISH_HOOKED
  set -g _RUSTTY_FISH_HOOKED 1
  set -g _rustty_last_env "__unset__"

  function _rustty_escape_osc
    set -l v (string replace -a '\\' '\\\\' -- "$argv[1]")
    set v (string replace -a ';' '\x3b' -- "$v")
    string replace -ra '[\r\n\e\a]+' ' ' -- "$v"
  end

  function _rustty_report_env
    set -l parts
    if set -q VIRTUAL_ENV; and test -n "$VIRTUAL_ENV"
      set -a parts (string join ':' venv (path basename -- "$VIRTUAL_ENV"))
    end
    if set -q CONDA_DEFAULT_ENV; and test -n "$CONDA_DEFAULT_ENV"
      set -a parts "conda:$CONDA_DEFAULT_ENV"
    end
    if set -q IN_NIX_SHELL; and test -n "$IN_NIX_SHELL"
      set -a parts "nix"
    end
    if set -q DIRENV_DIR; and test -n "$DIRENV_DIR"
      set -a parts "direnv"
    end
    set -l label (string join ' · ' -- $parts)
    set -l sig "$label|$VIRTUAL_ENV|$CONDA_PREFIX|$CONDA_DEFAULT_ENV|$IN_NIX_SHELL|$DIRENV_DIR"
    if test "$sig" = "$_rustty_last_env"
      return
    end
    set -g _rustty_last_env "$sig"
    if test -z "$label"
      printf '\e]633;P;EnvReset=1\a'
      return
    end
    printf '\e]633;P;Env=%s\a' (_rustty_escape_osc "$label")
    printf '\e]633;P;EnvVar=VIRTUAL_ENV=%s\a' (_rustty_escape_osc "$VIRTUAL_ENV")
    printf '\e]633;P;EnvVar=CONDA_PREFIX=%s\a' (_rustty_escape_osc "$CONDA_PREFIX")
    printf '\e]633;P;EnvVar=CONDA_DEFAULT_ENV=%s\a' (_rustty_escape_osc "$CONDA_DEFAULT_ENV")
    printf '\e]633;P;EnvVar=IN_NIX_SHELL=%s\a' (_rustty_escape_osc "$IN_NIX_SHELL")
    printf '\e]633;P;EnvVar=DIRENV_DIR=%s\a' (_rustty_escape_osc "$DIRENV_DIR")
  end

  function _rustty_prompt --on-event fish_prompt
    printf '\e]7;file://%s%s\a' (hostname) "$PWD"
    _rustty_report_env
    if functions -q fish_prompt; and not functions -q _rustty_orig_fish_prompt
      functions -c fish_prompt _rustty_orig_fish_prompt
      function fish_prompt
        _rustty_orig_fish_prompt
        printf '\e]133;B\a'
      end
    end
    printf '\e]133;A\a'
  end

  function _rustty_preexec --on-event fish_preexec
    set -l cmd (_rustty_escape_osc "$argv")
    if test -n "$cmd"
      printf '\e]633;E;%s\a' "$cmd"
    end
    printf '\e]133;C\a'
  end

  function _rustty_postexec --on-event fish_postexec
    printf '\e]133;D;%d\a' "$status"
  end

  if set -q INSIDE_MACROS; and test -n "$INSIDE_MACROS"
    function _macros_osc51
      set -l verb "$argv[1]"
      set -l payload "$verb"
      for arg in $argv[2..-1]
        set payload "$payload;"(_rustty_escape_osc "$arg")
      end
      printf '\e]51;E;%s\a' "$payload"
    end
    if not type -q m
      function m; _macros_osc51 find-file $argv; end
    end
    if not type -q mdiff
      function mdiff; _macros_osc51 ediff $argv; end
    end
    if not type -q mgit
      function mgit
        if test (count $argv) -gt 0
          _macros_osc51 magit $argv[1]
        else
          _macros_osc51 magit "$PWD"
        end
      end
    end
    if not type -q mdired
      function mdired
        if test (count $argv) -gt 0
          _macros_osc51 dired $argv[1]
        else
          _macros_osc51 dired "$PWD"
        end
      end
    end
    if not type -q mhex
      function mhex; _macros_osc51 hex $argv; end
    end
    if not functions -q ssh
      function ssh --wraps ssh
        switch "$TERM"
          case 'xterm*' 'screen*' 'tmux*' 'vt*' dumb linux 'rxvt*'
            command ssh $argv
          case '*'
            env TERM=xterm-256color command ssh $argv
        end
      end
    end
  end
end
"#;

const PWSH_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) + OSC 633 (Env) + OSC 51 (Macros) for PowerShell
if (-not $global:_RusttyPwshHooked) {
  $global:_RusttyPwshHooked = $true
  $global:_RusttyInitialized = $false
  $global:_RusttyLastEnv = "__unset__"
  $global:_RusttyOrigPrompt = $function:prompt

  function global:_Rustty-EscapeOsc([string]$Value) {
    if ($null -eq $Value) { return "" }
    $v = $Value.Replace('\', '\\').Replace(';', '\x3b')
    return ($v -replace "[\r\n`e`a]+", ' ')
  }

  function global:_Rustty-ReportEnv {
    $parts = @()
    if ($env:VIRTUAL_ENV) {
      $parts += ("venv:" + (Split-Path -Leaf $env:VIRTUAL_ENV))
    }
    if ($env:CONDA_DEFAULT_ENV) {
      $parts += ("conda:" + $env:CONDA_DEFAULT_ENV)
    }
    if ($env:IN_NIX_SHELL) {
      $parts += "nix"
    }
    if ($env:DIRENV_DIR) {
      $parts += "direnv"
    }
    $label = $parts -join " · "
    $sig = "$label|$env:VIRTUAL_ENV|$env:CONDA_PREFIX|$env:CONDA_DEFAULT_ENV|$env:IN_NIX_SHELL|$env:DIRENV_DIR"
    if ($sig -eq $global:_RusttyLastEnv) { return "" }
    $global:_RusttyLastEnv = $sig
    $e = [char]27
    $b = [char]7
    if (-not $label) {
      return "${e}]633;P;EnvReset=1${b}"
    }
    $out = "${e}]633;P;Env=$(_Rustty-EscapeOsc $label)${b}"
    $out += "${e}]633;P;EnvVar=VIRTUAL_ENV=$(_Rustty-EscapeOsc $env:VIRTUAL_ENV)${b}"
    $out += "${e}]633;P;EnvVar=CONDA_PREFIX=$(_Rustty-EscapeOsc $env:CONDA_PREFIX)${b}"
    $out += "${e}]633;P;EnvVar=CONDA_DEFAULT_ENV=$(_Rustty-EscapeOsc $env:CONDA_DEFAULT_ENV)${b}"
    $out += "${e}]633;P;EnvVar=IN_NIX_SHELL=$(_Rustty-EscapeOsc $env:IN_NIX_SHELL)${b}"
    $out += "${e}]633;P;EnvVar=DIRENV_DIR=$(_Rustty-EscapeOsc $env:DIRENV_DIR)${b}"
    return $out
  }

  function global:prompt {
    $ok = $?
    $code = if ($ok) { 0 } elseif ($LASTEXITCODE -is [int] -and $LASTEXITCODE -ne 0) { $LASTEXITCODE } else { 1 }
    $e = [char]27
    $b = [char]7
    $prefix = ""
    if ($global:_RusttyInitialized) {
      $prefix += "${e}]133;D;${code}${b}"
    } else {
      $global:_RusttyInitialized = $true
    }
    $cwd = (Get-Location).ProviderPath -replace '\\', '/'
    if (-not $cwd.StartsWith('/')) { $cwd = "/$cwd" }
    $hostName = if ($env:COMPUTERNAME) { $env:COMPUTERNAME } else { "localhost" }
    $prefix += "${e}]7;file://${hostName}${cwd}${b}"
    $prefix += (_Rustty-ReportEnv)
    $prefix += "${e}]133;A${b}"
    $body = if ($global:_RusttyOrigPrompt) { & $global:_RusttyOrigPrompt } else { "PS $($executionContext.SessionState.Path.CurrentLocation)> " }
    return "${prefix}${body}${e}]133;B${b}"
  }

  if ($env:INSIDE_MACROS) {
    function global:_Macros-Osc51 {
      param([string]$Verb, [string[]]$Rest)
      $e = [char]27
      $b = [char]7
      $payload = $Verb
      foreach ($a in $Rest) {
        $payload += ";" + (_Rustty-EscapeOsc $a)
      }
      [Console]::Write("${e}]51;E;${payload}${b}")
    }
    if (-not (Get-Command m -ErrorAction SilentlyContinue)) {
      function global:m { _Macros-Osc51 "find-file" $args }
    }
    if (-not (Get-Command mdiff -ErrorAction SilentlyContinue)) {
      function global:mdiff { _Macros-Osc51 "ediff" $args }
    }
    if (-not (Get-Command mgit -ErrorAction SilentlyContinue)) {
      function global:mgit {
        $dir = if ($args.Count -gt 0) { $args[0] } else { (Get-Location).ProviderPath }
        _Macros-Osc51 "magit" @($dir)
      }
    }
    if (-not (Get-Command mdired -ErrorAction SilentlyContinue)) {
      function global:mdired {
        $dir = if ($args.Count -gt 0) { $args[0] } else { (Get-Location).ProviderPath }
        _Macros-Osc51 "dired" @($dir)
      }
    }
    if (-not (Get-Command mhex -ErrorAction SilentlyContinue)) {
      function global:mhex { _Macros-Osc51 "hex" $args }
    }
  }
}
"#;

const NU_HOOK_SCRIPT: &str = r#"# Rustty OSC 7 (CWD) + OSC 133 (Prompt Marks) + OSC 633 (Cmd/Env) + OSC 51 (Macros) for Nushell
def _rustty_escape_osc [val: string] {
  $val | str replace --all '\' '\\' | str replace --all ';' '\x3b' | str replace --all --regex '[\r\n\u{1b}\u{07}]+' ' '
}

def --env _rustty_pre_prompt [] {
  let code = ($env.LAST_EXIT_CODE? | default 0)
  if ($env._RUSTTY_NU_INIT? | default false) {
    print -n $"\e]133;D;($code)\u{07}"
  } else {
    $env._RUSTTY_NU_INIT = true
  }
  let host = ($env.HOST? | default ($env.HOSTNAME? | default "localhost"))
  print -n $"\e]7;file://($host)($env.PWD)\u{07}"

  mut parts = []
  let venv = ($env.VIRTUAL_ENV? | default "")
  if ($venv | is-not-empty) {
    $parts = ($parts | append $"venv:($venv | path basename)")
  }
  let conda = ($env.CONDA_DEFAULT_ENV? | default "")
  if ($conda | is-not-empty) {
    $parts = ($parts | append $"conda:($conda)")
  }
  let nix = ($env.IN_NIX_SHELL? | default "")
  if ($nix | is-not-empty) {
    $parts = ($parts | append "nix")
  }
  let direnv = ($env.DIRENV_DIR? | default "")
  if ($direnv | is-not-empty) {
    $parts = ($parts | append "direnv")
  }
  let label = ($parts | str join " · ")
  let conda_prefix = ($env.CONDA_PREFIX? | default "")
  let sig = $"($label)|($venv)|($conda_prefix)|($conda)|($nix)|($direnv)"
  if ($env._RUSTTY_LAST_ENV? | default "__unset__") != $sig {
    $env._RUSTTY_LAST_ENV = $sig
    if ($label | is-empty) {
      print -n "\e]633;P;EnvReset=1\u{07}"
    } else {
      print -n $"\e]633;P;Env=(_rustty_escape_osc $label)\u{07}"
      print -n $"\e]633;P;EnvVar=VIRTUAL_ENV=(_rustty_escape_osc $venv)\u{07}"
      print -n $"\e]633;P;EnvVar=CONDA_PREFIX=(_rustty_escape_osc $conda_prefix)\u{07}"
      print -n $"\e]633;P;EnvVar=CONDA_DEFAULT_ENV=(_rustty_escape_osc $conda)\u{07}"
      print -n $"\e]633;P;EnvVar=IN_NIX_SHELL=(_rustty_escape_osc $nix)\u{07}"
      print -n $"\e]633;P;EnvVar=DIRENV_DIR=(_rustty_escape_osc $direnv)\u{07}"
    }
  }
  print -n "\e]133;A\u{07}"
}

def _rustty_pre_exec [] {
  let cmd = (commandline | str trim)
  if ($cmd | is-not-empty) {
    print -n $"\e]633;E;(_rustty_escape_osc $cmd)\u{07}"
  }
  print -n "\e]133;C\u{07}"
}

$env.config = ($env.config | upsert hooks.pre_prompt ($env.config.hooks.pre_prompt | append { _rustty_pre_prompt }))
$env.config = ($env.config | upsert hooks.pre_execution ($env.config.hooks.pre_execution | append { _rustty_pre_exec }))
let _rustty_orig_prompt = ($env.PROMPT_COMMAND? | default { $env.PWD })
$env.PROMPT_COMMAND = {||
  let rendered = (if (($_rustty_orig_prompt | describe) == "closure") { do $_rustty_orig_prompt } else { $_rustty_orig_prompt })
  $"($rendered)\e]133;B\u{07}"
}

def _macros_osc51 [verb: string, ...args: string] {
  mut payload = $verb
  for arg in $args {
    $payload = $"($payload);(_rustty_escape_osc $arg)"
  }
  print -n $"\e]51;E;($payload)\u{07}"
}

def m [...files: string] { _macros_osc51 "find-file" ...$files }
def mdiff [a: string, b: string] { _macros_osc51 "ediff" $a $b }
def mgit [dir?: string] { _macros_osc51 "magit" ($dir | default $env.PWD) }
def mdired [dir?: string] { _macros_osc51 "dired" ($dir | default $env.PWD) }
def mhex [file: string] { _macros_osc51 "hex" $file }
"#;
