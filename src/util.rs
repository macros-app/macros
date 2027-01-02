//! Small cross-cutting helpers with no better home.

/// Expand a leading `~/` to the home directory ([`crate::runtime::home_dir`]:
/// `$HOME`, else `%USERPROFILE%`, since Windows rarely sets `HOME`) — the one
/// shell convenience that `std::process::Command` and the raw filesystem APIs
/// don't provide. Used at every spot that takes a user-supplied program or
/// file path (LSP commands, `call-process` / `make-process`, file finding), so
/// `~/bin/foo` resolves instead of being looked up as a literal path beginning
/// with `~`.
///
/// Only a leading `~/` is special; bare names, absolute paths, and a `~` that
/// appears anywhere else are returned unchanged. `~user` (another user's home)
/// is intentionally not supported — it needs passwd lookups and is rarely what
/// anyone means in this editor's configs.
pub(crate) fn expand_tilde(input: &str) -> String {
    if let Some(rest) = input.strip_prefix("~/")
        && let Some(home) = crate::runtime::home_dir()
    {
        return format!("{}/{rest}", home.display());
    }
    input.to_string()
}

/// Spawn a child without giving it a console window of its own. The Windows
/// build is a GUI-subsystem app (no console — see the `windows_subsystem`
/// attribute in main.rs), so every console program it starts (LSP servers,
/// git, gpg, `call-process`, …) would otherwise pop up a fresh terminal
/// window. `CREATE_NO_WINDOW` suppresses that; piped stdio is unaffected. A
/// no-op off Windows. Apply it at every production `Command` spawn site.
pub(crate) trait HideConsole {
    fn hide_console(&mut self) -> &mut Self;
}

impl HideConsole for std::process::Command {
    fn hide_console(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            self.creation_flags(CREATE_NO_WINDOW);
        }
        self
    }
}

/// Collapse every run of whitespace (spaces, tabs, newlines) to a single space
/// and trim the ends. Used anywhere multi-line text must render on ONE line —
/// gpui's `shape_line` *panics* (aborting the app) on an embedded newline, and
/// LSP servers routinely hand back multi-line completion `detail` and diagnostic
/// messages. Collapsing (rather than only stripping newlines) also keeps a
/// re-flowed signature or error tidy in the popup / echo area.
pub(crate) fn single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true; // start true to trim leading whitespace
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Whether `c` is a line-break character (LF, CR, or Unicode line/paragraph
/// separator).
pub(crate) fn is_line_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}')
}

/// Strip trailing line-break characters (`\r`, `\n`, U+2028, U+2029) while
/// preserving intentional spaces and any earlier content.
pub(crate) fn trim_trailing_line_breaks(s: &str) -> &str {
    s.trim_end_matches(is_line_break)
}

/// Fast non-cryptographic content fingerprint (auto-revert, sidecar names).
pub(crate) fn content_hash(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = rustc_hash::FxHasher::default();
    h.write(bytes);
    h.write_usize(bytes.len());
    h.finish()
}

/// Constant-time string comparison (no early exit on the first differing byte).
pub(crate) fn constant_time_eq(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Create `dir` (and parents) and ensure it is private to the current user
/// (Unix: owned by our uid and mode `0700`, refusing a directory created by
/// another user in a shared `/tmp`).
pub(crate) fn ensure_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let meta = std::fs::symlink_metadata(dir)?;
        // SAFETY: getuid has no preconditions and cannot fail.
        if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} is not a directory owned by the current user",
                    dir.display()
                ),
            ));
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Encode `bytes` as lowercase hexadecimal (replaces `hex::encode`).
pub(crate) fn hex_encode(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0F) as usize] as char);
    }
    out
}

/// Decode ASCII hexadecimal into bytes (replaces `hex::decode`).
pub(crate) fn hex_decode(input: impl AsRef<[u8]>) -> Result<Vec<u8>, String> {
    let bytes = input.as_ref();
    if !bytes.len().is_multiple_of(2) {
        return Err("odd number of hex digits".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (pairs, _) = bytes.as_chunks::<2>();
    for &[hi, lo] in pairs {
        let h = hex_nibble(hi).ok_or_else(|| format!("invalid hex byte 0x{hi:02x}"))?;
        let l = hex_nibble(lo).ok_or_else(|| format!("invalid hex byte 0x{lo:02x}"))?;
        out.push((h << 4) | l);
    }
    Ok(out)
}

/// Cross-platform per-user cache directory (replaces `dirs::cache_dir`):
/// `~/Library/Caches` on macOS, `$XDG_CACHE_HOME` or `~/.cache` on other Unix,
/// `%LOCALAPPDATA%` on Windows.
pub(crate) fn cache_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::runtime::home_dir().map(|h| h.join("Library").join("Caches"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CACHE_HOME")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| crate::runtime::home_dir().map(|h| h.join(".cache")))
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_bytes_lenient(s: &str) -> (Vec<u8>, bool) {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex_nibble),
                bytes.get(i + 2).copied().and_then(hex_nibble),
            )
        {
            out.push((hi << 4) | lo);
            changed = true;
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    (out, changed)
}

/// Percent-decode `%XX` escapes in `s` (RFC 3986; `+` stays literal). Malformed
/// escapes pass through literally; decoded bytes are reassembled as lossy UTF-8.
pub(crate) fn percent_decode_lossy(s: &str) -> String {
    let (out, _) = percent_decode_bytes_lenient(s);
    String::from_utf8_lossy(&out).into_owned()
}

/// Lenient percent-decoding that passes malformed `%XX` escapes through
/// literally, returning `None` only if the decoded byte sequence is not valid UTF-8.
pub(crate) fn percent_decode_utf8_lenient(s: &str) -> Option<String> {
    let (out, _) = percent_decode_bytes_lenient(s);
    String::from_utf8(out).ok()
}

/// Decode valid `%XX` escapes into UTF-8, returning `None` if `s` contained no
/// valid percent-escapes or if the decoded bytes are not valid UTF-8.
pub(crate) fn percent_decode_if_changed(s: &str) -> Option<String> {
    let (out, changed) = percent_decode_bytes_lenient(s);
    changed.then(|| String::from_utf8(out).ok()).flatten()
}

/// Strict percent-decoding: returns `None` on malformed `%XX` escapes or
/// invalid UTF-8.
pub(crate) fn percent_decode_strict(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes.get(i + 1).copied().and_then(hex_nibble)?;
            let lo = bytes.get(i + 2).copied().and_then(hex_nibble)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Escape `s` for inclusion inside an AppleScript double-quoted string literal
/// (AppleScript recognizes only `\\` and `\"` inside `"..."`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Whether the file at `p` has an execute bit (always true off Unix, where the
/// extension decides).
#[cfg(unix)]
fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &std::path::Path) -> bool {
    true
}

/// The full path of executable `name` on `PATH` (Emacs `executable-find`),
/// falling back to `extra_dirs` when not found on `PATH`. A name with a path
/// separator is checked as given. On Windows, `.exe` / `.cmd` / `.bat` are
/// tried too.
pub fn executable_find_with_extra_dirs(
    name: &str,
    extra_dirs: &[std::path::PathBuf],
) -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    if name.is_empty() {
        return None;
    }
    let candidates = |dir: &Path| -> Vec<PathBuf> {
        let base = dir.join(name);
        if cfg!(windows) {
            // Suffixed forms first (Emacs `exec-suffixes` order): npm installs
            // an extensionless sh shim next to `foo.cmd`, and every file counts
            // as "executable" here, so trying the bare name first would return
            // the shim, which Windows can't run.
            [".exe", ".cmd", ".bat", ""]
                .iter()
                .map(|ext| PathBuf::from(format!("{}{ext}", base.display())))
                .collect()
        } else {
            vec![base]
        }
    };
    let runnable = |p: &Path| p.is_file() && is_executable(p);
    if name.contains(std::path::MAIN_SEPARATOR) || name.contains('/') {
        let p = PathBuf::from(name);
        return runnable(&p).then_some(p);
    }
    let mut search_dirs: Vec<PathBuf> = crate::process::getenv("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in extra_dirs {
        if !search_dirs.contains(extra) {
            search_dirs.push(extra.clone());
        }
    }
    search_dirs
        .iter()
        .flat_map(|dir| candidates(dir))
        .find(|p| runnable(p))
}

/// The full path of executable `name` on `PATH` (Emacs `executable-find`). A
/// name with a path separator is checked as given. On Windows, `.exe` / `.cmd`
/// / `.bat` are tried too.
pub fn executable_find(name: &str) -> Option<std::path::PathBuf> {
    executable_find_with_extra_dirs(name, &[])
}

#[cfg(test)]
mod tests {
    use super::{
        cache_dir, constant_time_eq, content_hash, expand_tilde, hex_decode, hex_encode,
        percent_decode_if_changed, percent_decode_lossy, percent_decode_strict,
        percent_decode_utf8_lenient, single_line,
    };

    #[test]
    fn util_helpers() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        assert_eq!(content_hash(b"hello"), content_hash(b"hello"));
        assert_ne!(content_hash(b"hello"), content_hash(b"world"));
        assert_eq!(percent_decode_lossy("a%20b%2Fc%ZZ"), "a b/c%ZZ");
        assert_eq!(
            percent_decode_utf8_lenient("a%20b%ZZ").as_deref(),
            Some("a b%ZZ")
        );
        assert_eq!(percent_decode_utf8_lenient("a%FF"), None);
        assert_eq!(percent_decode_if_changed("plain"), None);
        assert_eq!(percent_decode_if_changed("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode_strict("a%20b%2Fc").as_deref(), Some("a b/c"));
        assert_eq!(percent_decode_strict("a%ZZ"), None);
        assert_eq!(hex_encode([0x00, 0xab, 0xff]), "00abff");
        assert_eq!(hex_decode("00ABff").unwrap(), vec![0x00, 0xab, 0xff]);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
        let _ = cache_dir();
    }

    #[test]
    fn single_line_collapses_and_trims() {
        assert_eq!(single_line("a\nb"), "a b");
        assert_eq!(
            single_line("('a -> 'b) ->\n  'a list ->\n  'b list"),
            "('a -> 'b) -> 'a list -> 'b list"
        );
        assert_eq!(
            single_line("  leading\ttabs\r\nand crlf  "),
            "leading tabs and crlf"
        );
        assert_eq!(single_line("nochange"), "nochange");
        assert!(!single_line("x\ny").contains('\n'));
    }

    #[test]
    fn expands_leading_home_only() {
        // SAFETY: single-threaded test; no other thread reads HOME concurrently.
        unsafe { std::env::set_var("HOME", "/home/tester") };
        assert_eq!(
            expand_tilde("~/.opam/bin/ocaml_lsp"),
            "/home/tester/.opam/bin/ocaml_lsp"
        );
        // Bare names and absolute paths pass through untouched.
        assert_eq!(expand_tilde("rust-analyzer"), "rust-analyzer");
        assert_eq!(expand_tilde("/usr/bin/gopls"), "/usr/bin/gopls");
        // Only a leading `~/` is special; `~` elsewhere is literal.
        assert_eq!(expand_tilde("./~/foo"), "./~/foo");
        assert_eq!(expand_tilde("~user/foo"), "~user/foo");
    }

    #[test]
    #[cfg(unix)]
    fn finds_programs_on_path() {
        assert!(super::executable_find("sh").is_some_and(|p| p.ends_with("sh")));
        assert!(super::executable_find("surely-not-a-real-program-xyz").is_none());
        assert!(super::executable_find("/bin/sh").is_some());
        assert!(super::executable_find("").is_none());
    }
}
