//! POSIX shell quoting and remote script builders.

// --- Quoting ---------------------------------------------------------------

/// Quote `s` as one POSIX shell word: single quotes, with each embedded `'`
/// written as `'\''`. Nothing inside single quotes is special to `/bin/sh`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A host-side path as a shell word: home-relative paths expand `$HOME`
/// (quoted `~` would not), everything else is [`sh_quote`]d.
pub fn sh_path(path: &str) -> String {
    match path.strip_prefix('~') {
        Some("") => "\"$HOME\"".to_string(),
        Some(rest) if rest.starts_with('/') => format!("\"$HOME\"{}", sh_quote(rest)),
        _ => sh_quote(path),
    }
}

/// The command line ssh hands to the remote login shell for a script of
/// `script_len` bytes: `/bin/sh` reads exactly that many bytes of stdin as its
/// script (the rest of stdin is left for the script, e.g. a file to write).
/// Fixed text with no backslash, `!` or newline, so bash, zsh, fish and csh
/// all pass it through to `/bin/sh` unchanged.
pub fn login_command(script_len: usize) -> String {
    format!("exec /bin/sh -c 'eval \"$(dd bs=1 count={script_len} 2>/dev/null)\"'")
}

/// Marks the start of a script's real output: anything a login shell's rc
/// files print to stdout before it is skipped.
pub(super) const SENTINEL: &[u8] = b"\x01macros-ok\n";

/// Shared prelude: C locale, and `st` printing a file's stamp (mtime, size,
/// inode) with GNU/busybox `stat -c` or BSD/macOS `stat -f`.
const PRELUDE: &str = "LC_ALL=C; export LC_ALL\n\
st() { stat -L -c '%Y %s %i' -- \"$1\" 2>/dev/null || stat -L -f '%m %z %i' -- \"$1\" 2>/dev/null; }\n";

/// Exit codes the scripts use (ssh itself uses 255).
pub(super) const EXIT_NOT_FOUND: i32 = 2;
pub(super) const EXIT_IS_DIR: i32 = 3;
pub(super) const EXIT_FAILED: i32 = 4;
pub(super) const EXIT_CHANGED: i32 = 9;

/// Read a file: its stamp line, then its bytes.
pub fn read_script(path: &str) -> String {
    format!(
        "{PRELUDE}f={}\n\
[ -e \"$f\" ] || exit {EXIT_NOT_FOUND}\n\
[ -d \"$f\" ] && exit {EXIT_IS_DIR}\n\
[ -r \"$f\" ] || {{ echo \"$f: Permission denied\" >&2; exit {EXIT_FAILED}; }}\n\
s=$(st \"$f\")\n\
printf '\\001macros-ok\\n%s\\n' \"$s\"\n\
exec cat -- \"$f\"\n",
        sh_path(path)
    )
}

/// Classify a path: `d` (directory), `f` (anything else that exists) or `-`.
pub fn kind_script(path: &str) -> String {
    format!(
        "f={}\nprintf '\\001macros-ok\\n'\n\
if [ -d \"$f\" ]; then echo d; elif [ -e \"$f\" ] || [ -L \"$f\" ]; then echo f; else echo -; fi\n",
        sh_path(path)
    )
}

/// List a directory: NUL-terminated `d/name` / `f/name` records.
pub fn list_script(path: &str) -> String {
    format!(
        "d={}\n\
cd -- \"$d\" 2>/dev/null || {{ [ -e \"$d\" ] || exit {EXIT_NOT_FOUND}; echo \"$d: cannot open directory\" >&2; exit {EXIT_FAILED}; }}\n\
printf '\\001macros-ok\\n'\n\
for f in .* *; do\n\
  case $f in .|..) continue;; esac\n\
  if [ -d \"$f\" ]; then t=d; elif [ -e \"$f\" ] || [ -L \"$f\" ]; then t=f; else continue; fi\n\
  printf '%s/%s\\000' \"$t\" \"$f\"\n\
done\n",
        sh_path(path)
    )
}

/// Write stdin to a file atomically (see the module doc). `expect` is the
/// stamp the caller's copy is based on, `none` (it didn't exist) or `*` (don't
/// check); on a mismatch the script prints the current stamp and exits
/// [`EXIT_CHANGED`] without writing. On success it prints the new stamp.
pub fn write_script(path: &str, expect: &str) -> String {
    format!(
        "{PRELUDE}f={path}; exp={expect}\n\
if [ -L \"$f\" ]; then t=$(readlink -f -- \"$f\" 2>/dev/null) && [ -n \"$t\" ] && f=$t; fi\n\
cur=; [ -e \"$f\" ] && cur=$(st \"$f\")\n\
if [ \"$exp\" != '*' ] && [ -n \"$cur\" ] && [ \"$cur\" != \"$exp\" ]; then printf '\\001macros-ok\\n%s\\n' \"$cur\"; exit {EXIT_CHANGED}; fi\n\
um=$(umask); inplace=\n\
if [ -e \"$f\" ]; then\n\
  [ -d \"$f\" ] && {{ echo \"$f: Is a directory\" >&2; exit {EXIT_FAILED}; }}\n\
  [ -w \"$f\" ] || {{ echo \"$f is not writable\" >&2; exit {EXIT_FAILED}; }}\n\
  set -- $(stat -L -c '%a %h %u' -- \"$f\" 2>/dev/null || stat -L -f '%Lp %l %u' -- \"$f\" 2>/dev/null)\n\
  mode=${{1:-644}}; links=${{2:-1}}; owner=${{3:-$(id -u)}}\n\
  if [ \"$links\" -gt 1 ] || [ \"$owner\" != \"$(id -u)\" ]; then inplace=1; fi\n\
else\n\
  mode=$(printf '%o' $(( 0666 & ~0$um )))\n\
fi\n\
if [ -z \"$inplace\" ]; then\n\
  tmp=\"$(dirname -- \"$f\")/.$(basename -- \"$f\").macros-save-$$\"\n\
  if (umask 077; set -C; : > \"$tmp\") 2>/dev/null; then\n\
    if cat > \"$tmp\" && chmod \"$mode\" \"$tmp\" && mv -f -- \"$tmp\" \"$f\"; then :; else rm -f -- \"$tmp\"; exit {EXIT_FAILED}; fi\n\
  elif [ -e \"$f\" ]; then inplace=1\n\
  else echo \"$f: cannot create file (missing or unwritable directory)\" >&2; exit {EXIT_FAILED}\n\
  fi\n\
fi\n\
if [ -n \"$inplace\" ]; then cat > \"$f\" || exit {EXIT_FAILED}; fi\n\
printf '\\001macros-ok\\n%s\\n' \"$(st \"$f\")\"\n",
        path = sh_path(path),
        expect = sh_quote(expect),
    )
}

/// Run `program` with `args` (each one word) in the host's home directory.
pub fn command_script(program: &str, args: &[String]) -> String {
    let mut line = sh_quote(program);
    for arg in args {
        line.push(' ');
        line.push_str(&sh_path(arg));
    }
    format!("cd || exit {EXIT_FAILED}\nprintf '\\001macros-ok\\n'\n{line}\n")
}
