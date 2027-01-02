//! The unlocked `authinfo.gpg` secrets store behind scheme/secrets.scm.
//!
//! The file is netrc/authinfo lines (`machine H login U port P password S`),
//! encrypted symmetrically with one master passphrase — the user types it once
//! per session and every package asks this store (via `secret-get`) instead of
//! prompting. gpg does the crypto: `--pinentry-mode loopback --passphrase-fd 0`
//! takes the passphrase on stdin (then, for encryption, the plaintext after it),
//! so neither the passphrase nor a password ever reaches argv or a temp file.
//! `--no-symkey-cache` keeps gpg-agent from caching the passphrase on its own:
//! locking here really locks.
//!
//! Decrypted entries, the passphrase (needed to re-encrypt on save) and any
//! passwords typed but not saved this session live only in engine-thread memory; Scheme sees one password per lookup, never the
//! whole file. Lines that aren't entries (comments, blanks, `default …`) are
//! kept verbatim, so hand edits survive a save.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::util::HideConsole;

/// The (host, user, port) a lookup, save or forget is about.
#[derive(Clone, Copy, Debug)]
struct Query<'a> {
    host: &'a str,
    user: &'a str,
    port: &'a str,
}

impl<'a> Query<'a> {
    fn new(host: &'a str, user: &'a str, port: &'a str) -> Self {
        Self { host, user, port }
    }
}

/// Why a store operation failed. The `Display` text is what Scheme sees — it
/// never contains the passphrase or a password.
#[derive(Debug)]
enum AuthError {
    /// An empty or multi-line passphrase.
    BadPassphrase,
    /// A secret spanning lines: the netrc format has no way to write one, and
    /// a raw newline would split the entry across two lines of the file.
    MultiLineSecret,
    Locked,
    WrongPassphrase,
    /// gpg failed; its last stderr line, minus the `gpg: ` prefix.
    Gpg(String),
    /// The gpg binary couldn't be started.
    Spawn(PathBuf, std::io::Error),
    Io(std::io::Error),
    NotUtf8,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPassphrase => f.write_str("the passphrase must be one non-empty line"),
            Self::MultiLineSecret => f.write_str("a secret must be a single line"),
            Self::Locked => f.write_str("authinfo is locked"),
            Self::WrongPassphrase => f.write_str("wrong passphrase"),
            Self::Gpg(msg) => f.write_str(msg),
            Self::Spawn(gpg, e) => write!(f, "can't run {}: {e}", gpg.display()),
            Self::Io(e) => write!(f, "{e}"),
            Self::NotUtf8 => f.write_str("authinfo file is not UTF-8"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<std::io::Error> for AuthError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// A fallible primitive's Scheme result: "" on success, else the message.
fn status<T>(result: Result<T, AuthError>) -> String {
    result.err().map(|e| e.to_string()).unwrap_or_default()
}

/// One authinfo line: a parsed entry, or anything else kept as-is.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    Entry(Vec<(String, String)>),
    Raw(String),
}

impl Line {
    fn get(&self, key: &str) -> Option<&str> {
        match self {
            Line::Entry(fields) => fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str()),
            Line::Raw(_) => None,
        }
    }

    /// Return the secret value of this entry (`password`, or Emacs
    /// `auth-source`'s `secret` alias).
    fn password(&self) -> Option<&str> {
        self.get("password").or_else(|| self.get("secret"))
    }

    /// Does this entry serve `q`? An empty `user` / `port` in the query
    /// matches anything; an entry with no `port` matches any port.
    fn matches(&self, q: Query) -> bool {
        let Line::Entry(_) = self else { return false };
        if self.get("machine") != Some(q.host) || self.password().is_none() {
            return false;
        }
        let user_ok = q.user.is_empty() || self.get("login") == Some(q.user);
        let port_ok = q.port.is_empty() || self.get("port").is_none_or(|p| p == q.port);
        user_ok && port_ok
    }
}

/// Split a line into tokens; `"…"` quotes a token with spaces (`\"`, `\\` escape).
fn tokenize(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '"' {
            chars.next();
            let mut tok = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => tok.extend(chars.next()),
                    c => tok.push(c),
                }
            }
            tokens.push(tok);
        } else {
            let mut tok = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                tok.push(c);
                chars.next();
            }
            tokens.push(tok);
        }
    }
    tokens
}

fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\');
    if plain {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn parse(text: &str) -> Vec<Line> {
    text.lines()
        .map(|line| {
            let tokens = tokenize(line);
            let is_entry = !line.trim_start().starts_with('#')
                && tokens.len() >= 2
                && tokens.len().is_multiple_of(2)
                && tokens[0] != "default"
                && tokens.chunks(2).any(|kv| kv[0] == "machine");
            if is_entry {
                Line::Entry(
                    tokens
                        .chunks(2)
                        .map(|kv| (kv[0].clone(), kv[1].clone()))
                        .collect(),
                )
            } else {
                Line::Raw(line.to_string())
            }
        })
        .collect()
}

fn serialize(lines: &[Line]) -> String {
    let mut out = String::new();
    for line in lines {
        match line {
            Line::Raw(raw) => out.push_str(raw),
            Line::Entry(fields) => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(k, v)| format!("{k} {}", quote(v)))
                    .collect();
                out.push_str(&parts.join(" "));
            }
        }
        out.push('\n');
    }
    out
}

/// The gpg binary: `gpg_command` if given, else `gpg` on `PATH` (falling back
/// to the usual install locations for GUI launches), else plain `gpg`.
fn resolve_gpg(gpg_command: &str) -> PathBuf {
    if !gpg_command.is_empty() {
        return crate::util::expand_tilde(gpg_command).into();
    }
    let extra = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
    ];
    crate::util::executable_find_with_extra_dirs("gpg", &extra)
        .unwrap_or_else(|| PathBuf::from("gpg"))
}

/// Run gpg with the passphrase (then `data`) on stdin → stdout bytes, or an
/// error built from gpg's stderr (which never echoes the passphrase).
fn run_gpg(
    gpg: &Path,
    args: &[&str],
    passphrase: &str,
    data: &[u8],
    gnupg_home: Option<&Path>,
) -> Result<Vec<u8>, AuthError> {
    let mut cmd = Command::new(gpg);
    crate::process::apply_global(&mut cmd);
    cmd.args([
        "--batch",
        "--quiet",
        "--yes",
        "--no-symkey-cache",
        "--pinentry-mode",
        "loopback",
        "--passphrase-fd",
        "0",
    ])
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .hide_console();
    if let Some(home) = gnupg_home {
        cmd.env("GNUPGHOME", home);
    }
    let child = cmd
        .spawn()
        .map_err(|e| AuthError::Spawn(gpg.to_path_buf(), e))?;
    let mut input = Vec::with_capacity(passphrase.len() + 1 + data.len());
    input.extend_from_slice(passphrase.as_bytes());
    input.push(b'\n');
    input.extend_from_slice(data);
    let output = crate::process::output_with_stdin(child, input)?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(
        if stderr.contains("Bad session key") || stderr.contains("decryption failed") {
            AuthError::WrongPassphrase
        } else {
            AuthError::Gpg(
                stderr
                    .lines()
                    .rfind(|l| !l.trim().is_empty())
                    .unwrap_or("gpg failed")
                    .trim_start_matches("gpg: ")
                    .to_string(),
            )
        },
    )
}

fn decrypt(
    gpg: &Path,
    path: &Path,
    passphrase: &str,
    home: Option<&Path>,
) -> Result<String, AuthError> {
    let path = path.to_string_lossy();
    let bytes = run_gpg(gpg, &["--decrypt", &path], passphrase, &[], home)?;
    String::from_utf8(bytes).map_err(|_| AuthError::NotUtf8)
}

/// File modification metadata used to detect out-of-band updates to
/// `authinfo.gpg` (from another window, Scheme, or external `gpg` edits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Encrypt `plaintext` to `path` atomically: gpg writes a unique sibling temp
/// file (mode 0600), which is then renamed over the target.
fn encrypt(
    gpg: &Path,
    path: &Path,
    passphrase: &str,
    plaintext: &str,
    home: Option<&Path>,
) -> Result<(), AuthError> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_name = format!(
        "{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("authinfo.gpg"),
        std::process::id(),
        seq,
    );
    let tmp = path.with_file_name(tmp_name);
    let tmp_str = tmp.to_string_lossy();
    let result = run_gpg(
        gpg,
        &[
            "--symmetric",
            "--cipher-algo",
            "AES256",
            "--output",
            &tmp_str,
        ],
        passphrase,
        plaintext.as_bytes(),
        home,
    )
    .and_then(|_| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(std::fs::rename(&tmp, path)?)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[derive(Clone)]
struct Store {
    path: PathBuf,
    gpg: PathBuf,
    gpg_command: String,
    passphrase: String,
    lines: Vec<Line>,
    /// GNUPGHOME override, for tests only.
    gnupg_home: Option<PathBuf>,
    /// Last observed `(mtime, len)` of `path` when decrypted or written.
    disk_stamp: Option<FileStamp>,
}

impl Drop for Store {
    fn drop(&mut self) {
        // Best-effort clear of in-memory passphrase & entries when locking.
        self.passphrase.clear();
        self.lines.clear();
    }
}

impl Store {
    fn write(&mut self) -> Result<(), AuthError> {
        encrypt(
            &self.gpg,
            &self.path,
            &self.passphrase,
            &serialize(&self.lines),
            self.gnupg_home.as_deref(),
        )?;
        self.disk_stamp = file_stamp(&self.path);
        Ok(())
    }

    /// Re-decrypt `self.path` if it changed on disk since we last read or wrote
    /// it, so writes merge into the latest file instead of clobbering entries
    /// added from another editor window, Scheme, or external `gpg` edits.
    fn reload_if_changed_on_disk(&mut self) -> Result<bool, AuthError> {
        let current = file_stamp(&self.path);
        if current == self.disk_stamp {
            return Ok(false);
        }
        if current.is_some() {
            let text = decrypt(
                &self.gpg,
                &self.path,
                &self.passphrase,
                self.gnupg_home.as_deref(),
            )?;
            self.lines = parse(&text);
        }
        self.disk_stamp = current;
        Ok(true)
    }
}

/// Opaque snapshot of session-only (unsaved) secrets for [`AuthinfoSync`].
#[derive(Clone)]
pub struct SessionSnapshot {
    lines: Vec<Line>,
}

/// Snapshot of the unlocked store and/or session-only secrets synchronized
/// between `ScriptEngine` threads and the UI thread's [`SecretsVault`] global.
/// Its [`std::fmt::Debug`] implementation never prints passphrases or secrets.
#[derive(Clone)]
pub enum AuthinfoSync {
    /// The encrypted store was unlocked, saved, updated, or had its passphrase
    /// rotated. Carries the full store state alongside current session entries.
    Unlocked {
        store: StoreSnapshot,
        session: SessionSnapshot,
    },
    /// Only session-only (unsaved) secrets changed while the encrypted store
    /// state remained unchanged.
    SessionOnly(SessionSnapshot),
    /// The encrypted store and session memory were locked/cleared.
    Locked,
}

#[derive(Clone)]
pub struct StoreSnapshot {
    store: Store,
}

impl std::fmt::Debug for StoreSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let entries = summarize_lines(&self.store.lines).len();
        f.debug_struct("StoreSnapshot")
            .field("entries", &entries)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for SessionSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let session = summarize_lines(&self.lines).len();
        f.debug_struct("SessionSnapshot")
            .field("entries", &session)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for AuthinfoSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unlocked { store, session } => f
                .debug_struct("AuthinfoSync::Unlocked")
                .field("entries", &summarize_lines(&store.store.lines).len())
                .field("session", &summarize_lines(&session.lines).len())
                .finish(),
            Self::SessionOnly(session) => f
                .debug_struct("AuthinfoSync::SessionOnly")
                .field("session", &summarize_lines(&session.lines).len())
                .finish(),
            Self::Locked => f.write_str("AuthinfoSync::Locked"),
        }
    }
}

fn summarize_lines(lines: &[Line]) -> Vec<SecretEntrySummary> {
    lines
        .iter()
        .filter_map(|line| {
            let host = line.get("machine")?;
            line.password()?;
            Some(SecretEntrySummary {
                host: host.to_string(),
                user: line.get("login").unwrap_or("").to_string(),
                port: line.get("port").unwrap_or("").to_string(),
            })
        })
        .collect()
}

fn lookup_exact_in_lines(lines: &[Line], host: &str, user: &str, port: &str) -> Option<String> {
    lines
        .iter()
        .find(|l| {
            l.get("machine") == Some(host)
                && l.get("login").unwrap_or("") == user
                && l.get("port").unwrap_or("") == port
        })
        .and_then(Line::password)
        .map(|s| crate::util::trim_trailing_line_breaks(s).to_string())
}

/// Apply an [`AuthinfoSync`] snapshot directly into the current `ScriptEngine`
/// thread's `STORE` and/or `SESSION` without spawning `gpg` or running Scheme.
pub(crate) fn apply_sync_in_engine(sync: AuthinfoSync) {
    match sync {
        AuthinfoSync::Unlocked { store, session } => {
            STORE.with_borrow_mut(|s| *s = Some(store.store));
            SESSION.with_borrow_mut(|lines| *lines = session.lines);
        }
        AuthinfoSync::SessionOnly(session) => {
            SESSION.with_borrow_mut(|lines| *lines = session.lines);
        }
        AuthinfoSync::Locked => {
            lock();
        }
    }
}

fn snapshot_engine_state() -> AuthinfoSync {
    let session = SessionSnapshot {
        lines: SESSION.with_borrow(Clone::clone),
    };
    STORE.with_borrow(|s| match s {
        Some(store) => AuthinfoSync::Unlocked {
            store: StoreSnapshot {
                store: store.clone(),
            },
            session,
        },
        None => AuthinfoSync::SessionOnly(session),
    })
}

thread_local! {
    // Per engine thread (= per ScriptEngine), so parallel test engines never
    // share a store.
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
    // Passwords typed this session but NOT saved to the file ("Save? no"):
    // remembered in memory so the package doesn't re-prompt on every call,
    // gone at quit or `secrets-lock`. Usable without a store or passphrase.
    static SESSION: RefCell<Vec<Line>> = const { RefCell::new(Vec::new()) };
}

fn new_entry(q: Query, password: &str) -> Line {
    let mut fields = vec![("machine".to_string(), q.host.to_string())];
    if !q.user.is_empty() {
        fields.push(("login".into(), q.user.into()));
    }
    if !q.port.is_empty() {
        fields.push(("port".into(), q.port.into()));
    }
    fields.push(("password".into(), password.into()));
    Line::Entry(fields)
}

/// Replace the exact (host, user, port) entry in place, else append.
fn upsert(lines: &mut Vec<Line>, q: Query, password: &str) {
    let entry = new_entry(q, password);
    let exact = lines.iter().position(|l| {
        l.get("machine") == Some(q.host)
            && l.get("login").unwrap_or("") == q.user
            && l.get("port").unwrap_or("") == q.port
    });
    match exact {
        Some(i) => lines[i] = entry,
        None => lines.push(entry),
    }
}

fn find_password(lines: &[Line], q: Query) -> Option<String> {
    lines
        .iter()
        .find(|l| l.matches(q))
        .and_then(Line::password)
        .map(|s| crate::util::trim_trailing_line_breaks(s).to_string())
}

/// Whether `passphrase` is usable: one non-empty line.
fn check_passphrase(passphrase: &str) -> Result<(), AuthError> {
    if passphrase.is_empty() || passphrase.contains(crate::util::is_line_break) {
        return Err(AuthError::BadPassphrase);
    }
    Ok(())
}

/// Unlock `path` with `passphrase`. A missing file starts an empty store
/// (created on the first save) protected by this passphrase.
fn unlock(
    path: &str,
    gpg_command: &str,
    passphrase: &str,
    gnupg_home: Option<PathBuf>,
) -> Result<(), AuthError> {
    check_passphrase(passphrase)?;
    let path = PathBuf::from(crate::util::expand_tilde(path));
    let gpg = resolve_gpg(gpg_command);
    let (lines, disk_stamp) = if path.exists() {
        let text = decrypt(&gpg, &path, passphrase, gnupg_home.as_deref())?;
        (parse(&text), file_stamp(&path))
    } else {
        (Vec::new(), None)
    };
    STORE.with_borrow_mut(|s| {
        *s = Some(Store {
            path,
            gpg,
            gpg_command: gpg_command.to_string(),
            passphrase: passphrase.to_string(),
            lines,
            gnupg_home,
            disk_stamp,
        })
    });
    Ok(())
}

/// The password for `q`: the unlocked file first, then this session's unsaved
/// passwords. #f when locked and never typed.
fn lookup(q: Query) -> Option<String> {
    STORE
        .with_borrow(|s| s.as_ref().and_then(|store| find_password(&store.lines, q)))
        .or_else(|| SESSION.with_borrow(|lines| find_password(lines, q)))
}

/// Add or replace the entry for `q` and re-encrypt the file. On a failed
/// write the in-memory store is left as it was.
fn save(q: Query, password: &str) -> Result<(), AuthError> {
    // A pasted key often carries a trailing newline; anything inside is an error.
    let password = crate::util::trim_trailing_line_breaks(password);
    if password.contains(crate::util::is_line_break)
        || q.host.contains(crate::util::is_line_break)
        || q.user.contains(crate::util::is_line_break)
        || q.port.contains(crate::util::is_line_break)
    {
        return Err(AuthError::MultiLineSecret);
    }
    STORE.with_borrow_mut(|s| {
        let store = s.as_mut().ok_or(AuthError::Locked)?;
        store.reload_if_changed_on_disk()?;
        let before = store.lines.clone();
        upsert(&mut store.lines, q, password);
        store.write().inspect_err(|_| store.lines = before)
    })?;
    SESSION.with_borrow_mut(|lines| lines.retain(|l| !l.matches(q)));
    Ok(())
}

/// Remember an unsaved password for the rest of the session (memory only).
fn remember(q: Query, password: &str) {
    let password = crate::util::trim_trailing_line_breaks(password);
    SESSION.with_borrow_mut(|lines| upsert(lines, q, password));
}

/// Delete matching entries — session memory, the unlocked store, and (if the
/// store had one) the file: the service rejected the password, so it's gone
/// and the next `secret-get` prompts. → Ok(true) if anything was dropped.
fn forget(q: Query) -> Result<bool, AuthError> {
    let from_session = SESSION.with_borrow_mut(|lines| {
        let before = lines.len();
        lines.retain(|l| !l.matches(q));
        lines.len() != before
    });
    let from_store = STORE.with_borrow_mut(|s| {
        let Some(store) = s.as_mut() else {
            return Ok(false);
        };
        store.reload_if_changed_on_disk()?;
        let before = store.lines.clone();
        store.lines.retain(|l| !l.matches(q));
        if store.lines.len() == before.len() {
            return Ok(false);
        }
        store
            .write()
            .inspect_err(|_| store.lines = before)
            .map(|()| true)
    })?;
    Ok(from_session || from_store)
}

fn lock() {
    STORE.with_borrow_mut(|s| *s = None);
    SESSION.with_borrow_mut(Vec::clear);
}

fn change_passphrase(new: &str) -> Result<(), AuthError> {
    check_passphrase(new)?;
    STORE.with_borrow_mut(|s| {
        let store = s.as_mut().ok_or(AuthError::Locked)?;
        store.reload_if_changed_on_disk()?;
        let old = std::mem::replace(&mut store.passphrase, new.to_string());
        store.write().inspect_err(|_| store.passphrase = old)
    })
}

/// The gpg home for Scheme-driven unlocks: gpg's own default, except under
/// `cfg(test)`, where a fixed private dir keeps tests off the developer's real
/// ~/.gnupg and immune to tests that repoint `$HOME` process-wide (gpg derives
/// its home from it). Short and fixed: gpg-agent's socket path must fit in
/// sun_path, and repeated runs then reuse one agent instead of leaking one each.
fn primitive_gnupg_home() -> Option<PathBuf> {
    #[cfg(test)]
    {
        let home = PathBuf::from("/tmp/macros-test-gnupg");
        let _ = crate::util::ensure_private_dir(&home);
        Some(home)
    }
    #[cfg(not(test))]
    None
}

/// The reference inside a Scheme value, if it is one.
pub(crate) fn secret_ref_of(v: &macros_scheme::SchemeValue) -> Option<SecretRef> {
    v.as_custom::<SecretRef>().cloned()
}

/// A reference to a store entry, standing in for its value until the store
/// can answer: `(secret-get host user)` with no callback returns one, so
/// config can write `(set-option "psql-url" (secret-get "psql-url-1" "kyle"))`.
/// The option stores the reference (never the secret), and `get-option`
/// resolves it on each read via [`lookup`]. It's an opaque Scheme value, so it
/// can't be confused with a string; it prints as `#<secret user@host>`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SecretRef {
    pub host: String,
    pub user: String,
    pub port: String,
}

impl macros_scheme::UserData for SecretRef {
    fn type_name() -> &'static str {
        "secret-ref"
    }

    fn scheme_type_name(&self) -> &'static str {
        "secret-ref"
    }

    fn scheme_display(&self) -> String {
        format!("#<secret {}>", self.label())
    }
}

impl macros_scheme::IntoSchemeVal for SecretRef {
    fn into_scheme_val(self) -> macros_scheme::SchemeValue {
        macros_scheme::SchemeValue::custom(self)
    }
}

impl SecretRef {
    /// `user@host:port`, omitting empty parts (no secret in it).
    pub fn label(&self) -> String {
        let mut out = String::new();
        if !self.user.is_empty() {
            out.push_str(&self.user);
            out.push('@');
        }
        out.push_str(&self.host);
        if !self.port.is_empty() {
            out.push(':');
            out.push_str(&self.port);
        }
        out
    }

    /// The secret, if the store (or this session) has it right now.
    pub fn resolve(&self) -> Option<String> {
        lookup(Query::new(&self.host, &self.user, &self.port))
    }
}

// --- Settings GUI vault helpers ---------------------------------------------

/// Metadata for one saved entry in `authinfo.gpg` (never carries the password).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SecretEntrySummary {
    pub host: String,
    pub user: String,
    pub port: String,
}

impl SecretEntrySummary {
    pub fn label(&self) -> String {
        SecretRef {
            host: self.host.clone(),
            user: self.user.clone(),
            port: self.port.clone(),
        }
        .label()
    }

    pub fn reveal_key(&self, is_session: bool) -> (bool, String, String, String) {
        (
            is_session,
            self.host.clone(),
            self.user.clone(),
            self.port.clone(),
        )
    }
}

/// Validate `(host, user, port, password)` before writing a netrc entry.
pub(crate) fn validate_secret_fields(
    host: &str,
    user: &str,
    port: &str,
    password: &str,
) -> Result<(), String> {
    if host.trim().is_empty() {
        return Err("Host / machine name is required".to_string());
    }
    if host.contains(crate::util::is_line_break)
        || user.contains(crate::util::is_line_break)
        || port.contains(crate::util::is_line_break)
    {
        return Err("Host, user, and port must be single-line values".to_string());
    }
    let trimmed_pw = crate::util::trim_trailing_line_breaks(password);
    if trimmed_pw.is_empty() {
        return Err("Password / token is required".to_string());
    }
    if trimmed_pw.contains(crate::util::is_line_break) {
        return Err(AuthError::MultiLineSecret.to_string());
    }
    Ok(())
}

/// Mask a secret value for UI display (fixed minimum bullet width so short
/// passwords don't leak exact length trivially).
pub(crate) fn mask_secret_display(len: usize) -> String {
    "•".repeat(len.clamp(8, 24))
}

/// Resolve the active `authinfo.gpg` path from editor options (defaulting to
/// `~/.config/macros/authinfo.gpg` via [`crate::runtime::persistence_directory`],
/// matching `scheme/secrets.scm`).
pub(crate) fn default_authinfo_path(settings: &crate::settings::Settings) -> PathBuf {
    if let Some(crate::settings::OptionValue::Str(s)) = settings.get_raw("authinfo-file")
        && !s.trim().is_empty()
    {
        return PathBuf::from(crate::util::expand_tilde(s.trim()));
    }
    crate::runtime::persistence_directory().join("authinfo.gpg")
}

/// Resolve the configured `gpg-command` option (empty = auto-detect).
pub(crate) fn default_gpg_command(settings: &crate::settings::Settings) -> String {
    if let Some(crate::settings::OptionValue::Str(s)) = settings.get_raw("gpg-command") {
        s.trim().to_string()
    } else {
        String::new()
    }
}

/// Check whether `gpg` is executable (intended for background execution).
pub(crate) fn check_gpg_available(gpg_command: &str) -> Result<PathBuf, String> {
    let gpg = resolve_gpg(gpg_command);
    let mut cmd = Command::new(&gpg);
    crate::process::apply_global(&mut cmd);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .hide_console();
    match cmd.status() {
        Ok(st) if st.success() => Ok(gpg),
        Ok(_) => Err(format!("{} returned an error", gpg.display())),
        Err(e) => Err(format!("can't run {}: {e}", gpg.display())),
    }
}

/// In-memory unlocked `authinfo.gpg` store owned by the Settings GUI session.
/// Never persisted to `settings.json`; cleared immediately on Lock or Drop.
pub(crate) struct UnlockedVault {
    store: Store,
}

impl UnlockedVault {
    /// Unlock (or initialize in memory if the file doesn't exist yet) the
    /// encrypted store at `path`. Runs gpg synchronously; call off-thread from UI.
    pub fn unlock(path: PathBuf, gpg_command: String, passphrase: String) -> Result<Self, String> {
        check_passphrase(&passphrase).map_err(|e| e.to_string())?;
        let gpg = resolve_gpg(&gpg_command);
        let gnupg_home = primitive_gnupg_home();
        let (lines, disk_stamp) = if path.exists() {
            let text = decrypt(&gpg, &path, &passphrase, gnupg_home.as_deref())
                .map_err(|e| e.to_string())?;
            (parse(&text), file_stamp(&path))
        } else {
            (Vec::new(), None)
        };
        Ok(Self {
            store: Store {
                path,
                gpg,
                gpg_command,
                passphrase,
                lines,
                gnupg_home,
                disk_stamp,
            },
        })
    }

    fn from_snapshot(snapshot: StoreSnapshot) -> Self {
        Self {
            store: snapshot.store,
        }
    }

    pub fn snapshot(&self) -> StoreSnapshot {
        StoreSnapshot {
            store: self.store.clone(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.store.path
    }

    pub fn gpg_command(&self) -> &str {
        &self.store.gpg_command
    }

    pub fn passphrase(&self) -> &str {
        &self.store.passphrase
    }

    /// True if `authinfo.gpg` exists on disk and its `(mtime, len)` differs
    /// from the last version this vault decrypted or wrote.
    pub fn needs_disk_reload(&self) -> bool {
        let current = file_stamp(&self.store.path);
        current.is_some() && current != self.store.disk_stamp
    }

    /// List every credential entry (without passwords) in file order.
    pub fn entries(&self) -> Vec<SecretEntrySummary> {
        summarize_lines(&self.store.lines)
    }

    /// Look up the password for an exact `(host, user, port)` entry.
    pub fn lookup_exact(&self, host: &str, user: &str, port: &str) -> Option<String> {
        lookup_exact_in_lines(&self.store.lines, host, user, port)
    }

    /// Add or replace an entry and atomically re-encrypt `authinfo.gpg`.
    /// Reloads from disk first if the file changed out-of-band so concurrent
    /// entries are merged rather than overwritten.
    pub fn upsert_and_save(
        &mut self,
        host: &str,
        user: &str,
        port: &str,
        password: &str,
    ) -> Result<(), String> {
        validate_secret_fields(host, user, port, password)?;
        self.store
            .reload_if_changed_on_disk()
            .map_err(|e| e.to_string())?;
        let password = crate::util::trim_trailing_line_breaks(password);
        let before = self.store.lines.clone();
        upsert(
            &mut self.store.lines,
            Query::new(host.trim(), user.trim(), port.trim()),
            password,
        );
        self.store
            .write()
            .inspect_err(|_| self.store.lines = before)
            .map_err(|e| e.to_string())
    }

    /// Delete an exact `(host, user, port)` entry and re-encrypt `authinfo.gpg`.
    /// Reloads from disk first if the file changed out-of-band.
    pub fn delete_and_save(&mut self, host: &str, user: &str, port: &str) -> Result<bool, String> {
        self.store
            .reload_if_changed_on_disk()
            .map_err(|e| e.to_string())?;
        let before = self.store.lines.clone();
        self.store.lines.retain(|l| {
            !(l.get("machine") == Some(host)
                && l.get("login").unwrap_or("") == user
                && l.get("port").unwrap_or("") == port)
        });
        if self.store.lines.len() == before.len() {
            return Ok(false);
        }
        self.store
            .write()
            .inspect_err(|_| self.store.lines = before)
            .map(|()| true)
            .map_err(|e| e.to_string())
    }

    /// Re-encrypt `authinfo.gpg` with a new master passphrase.
    /// Reloads from disk first if the file changed out-of-band.
    pub fn change_passphrase(&mut self, new_passphrase: &str) -> Result<(), String> {
        check_passphrase(new_passphrase).map_err(|e| e.to_string())?;
        self.store
            .reload_if_changed_on_disk()
            .map_err(|e| e.to_string())?;
        let old = std::mem::replace(&mut self.store.passphrase, new_passphrase.to_string());
        self.store
            .write()
            .inspect_err(|_| self.store.passphrase = old)
            .map_err(|e| e.to_string())
    }
}

/// Process-wide GPUI global holding the Settings UI's unlocked vault and
/// session-only remembered entries for the current session only. Locking
/// clears both immediately.
#[derive(Default)]
pub(crate) struct SecretsVault {
    pub vault: Option<UnlockedVault>,
    session_lines: Vec<Line>,
}

impl Drop for SecretsVault {
    fn drop(&mut self) {
        self.vault = None;
        self.session_lines.clear();
    }
}

impl gpui::Global for SecretsVault {}

impl SecretsVault {
    pub fn is_unlocked(&self) -> bool {
        self.vault.is_some()
    }

    pub fn entries(&self) -> Vec<SecretEntrySummary> {
        self.vault
            .as_ref()
            .map(UnlockedVault::entries)
            .unwrap_or_default()
    }

    /// Session-only (unsaved) secrets remembered via `authinfo-remember`.
    pub fn session_entries(&self) -> Vec<SecretEntrySummary> {
        summarize_lines(&self.session_lines)
    }

    pub fn lookup_session_exact(&self, host: &str, user: &str, port: &str) -> Option<String> {
        lookup_exact_in_lines(&self.session_lines, host, user, port)
    }

    /// Remove any session-only entry matching `(host, user, port)` (e.g. once
    /// persisted into `authinfo.gpg` or explicitly forgotten).
    pub fn remove_session_exact(&mut self, host: &str, user: &str, port: &str) -> bool {
        let before = self.session_lines.len();
        self.session_lines.retain(|l| {
            !(l.get("machine") == Some(host)
                && l.get("login").unwrap_or("") == user
                && l.get("port").unwrap_or("") == port)
        });
        self.session_lines.len() != before
    }

    pub fn clear_all(&mut self) {
        self.vault = None;
        self.session_lines.clear();
    }

    pub fn apply_sync(&mut self, sync: &AuthinfoSync) {
        match sync {
            AuthinfoSync::Unlocked { store, session } => {
                self.vault = Some(UnlockedVault::from_snapshot(store.clone()));
                self.session_lines = session.lines.clone();
            }
            AuthinfoSync::SessionOnly(session) => {
                self.session_lines = session.lines.clone();
            }
            AuthinfoSync::Locked => {
                self.clear_all();
            }
        }
    }

    /// Build a sync payload representing the current global state (for seeding
    /// newly opened editor windows or broadcasting after a Settings edit).
    pub fn sync_snapshot(&self) -> Option<AuthinfoSync> {
        if let Some(vault) = &self.vault {
            Some(AuthinfoSync::Unlocked {
                store: vault.snapshot(),
                session: SessionSnapshot {
                    lines: self.session_lines.clone(),
                },
            })
        } else if !self.session_lines.is_empty() {
            Some(AuthinfoSync::SessionOnly(SessionSnapshot {
                lines: self.session_lines.clone(),
            }))
        } else {
            None
        }
    }
}

/// Register the `authinfo-*` primitives (the Rust half of scheme/secrets.scm).
/// Fallible ones return "" on success or an error message — never containing
/// the passphrase or a password. State mutations enqueue
/// [`crate::script::EditorCommand::SyncAuthinfo`] so the Settings window and
/// any other open editor windows stay immediately in sync.
pub(crate) fn register(reg: &mut crate::script::Registrar, queue: &crate::script::Queue) {
    // `(authinfo-unlock path gpg-command passphrase)` → "" | error. gpg-command
    // "" = auto-detect.
    {
        let q = queue.clone();
        reg.register_fn(
            "authinfo-unlock",
            move |path: String, gpg: String, passphrase: String| -> String {
                let res = unlock(&path, &gpg, &passphrase, primitive_gnupg_home());
                if res.is_ok() {
                    q.push(crate::script::EditorCommand::SyncAuthinfo(Box::new(
                        snapshot_engine_state(),
                    )));
                }
                status(res)
            },
        );
    }
    // `(authinfo-secret-ref host user port)` → an opaque reference to that
    // entry (what `secret-get` returns when called without a callback).
    reg.register_fn(
        "authinfo-secret-ref",
        |host: String, user: String, port: String| -> SecretRef { SecretRef { host, user, port } },
    );
    // `(secret-ref? v)` → #t for a reference.
    reg.register_fn("secret-ref?", |v: macros_scheme::SchemeValue| -> bool {
        secret_ref_of(&v).is_some()
    });
    reg.register_fn("authinfo-unlocked?", || -> bool {
        STORE.with_borrow(|s| s.is_some())
    });
    // Forget everything: the unlocked file and this session's unsaved passwords.
    {
        let q = queue.clone();
        reg.register_fn("authinfo-lock", move || {
            lock();
            q.push(crate::script::EditorCommand::SyncAuthinfo(Box::new(
                AuthinfoSync::Locked,
            )));
        });
    }
    // `(authinfo-lookup host user port)` → password, or #f. "" user/port = any.
    reg.register_fn(
        "authinfo-lookup",
        |host: String, user: String, port: String| -> Option<String> {
            lookup(Query::new(&host, &user, &port))
        },
    );
    {
        let q = queue.clone();
        reg.register_fn(
            "authinfo-save",
            move |host: String, user: String, port: String, password: String| -> String {
                let res = save(Query::new(&host, &user, &port), &password);
                if res.is_ok() {
                    q.push(crate::script::EditorCommand::SyncAuthinfo(Box::new(
                        snapshot_engine_state(),
                    )));
                }
                status(res)
            },
        );
    }
    // `(authinfo-remember host user port password)` — keep an unsaved password
    // in memory for the session.
    {
        let q = queue.clone();
        reg.register_fn(
            "authinfo-remember",
            move |host: String, user: String, port: String, password: String| {
                remember(Query::new(&host, &user, &port), &password);
                let session = SessionSnapshot {
                    lines: SESSION.with_borrow(Clone::clone),
                };
                q.push(crate::script::EditorCommand::SyncAuthinfo(Box::new(
                    AuthinfoSync::SessionOnly(session),
                )));
            },
        );
    }
    // `(authinfo-forget host user port)` → "" | error; deletes from the file too.
    {
        let q = queue.clone();
        reg.register_fn(
            "authinfo-forget",
            move |host: String, user: String, port: String| -> String {
                let res = forget(Query::new(&host, &user, &port));
                if matches!(res, Ok(true)) {
                    q.push(crate::script::EditorCommand::SyncAuthinfo(Box::new(
                        snapshot_engine_state(),
                    )));
                }
                status(res)
            },
        );
    }
    {
        let q = queue.clone();
        reg.register_fn("authinfo-change-passphrase", move |new: String| -> String {
            let res = change_passphrase(&new);
            if res.is_ok() {
                q.push(crate::script::EditorCommand::SyncAuthinfo(Box::new(
                    snapshot_engine_state(),
                )));
            }
            status(res)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_serialize_round_trip_keeps_raw_lines() {
        let text = "# my secrets\n\
                    machine db.example.com login kyle port 5432 password \"p w\\\"x\"\n\
                    \n\
                    default login anon password guest\n";
        let lines = parse(text);
        assert_eq!(lines[0], Line::Raw("# my secrets".into()));
        assert_eq!(lines[1].get("password"), Some("p w\"x"));
        assert_eq!(
            lines[3],
            Line::Raw("default login anon password guest".into())
        );
        assert_eq!(parse(&serialize(&lines)), lines);
    }

    #[test]
    fn matching_rules() {
        let lines = parse(
            "machine h login a port 1 password one\n\
             machine h login b password two\n",
        );
        let find = |u: &str, p: &str| {
            lines
                .iter()
                .find(|l| l.matches(Query::new("h", u, p)))
                .and_then(|l| l.get("password"))
        };
        assert_eq!(find("a", "1"), Some("one"));
        assert_eq!(find("a", "2"), None, "port mismatch");
        assert_eq!(
            find("b", "9"),
            Some("two"),
            "portless entry matches any port"
        );
        assert_eq!(find("", ""), Some("one"), "empty user/port match the first");
        assert!(!lines[0].matches(Query::new("other", "a", "1")));
    }

    #[test]
    fn secret_validation_and_masking() {
        assert!(validate_secret_fields("api.example.com", "kyle", "443", "tok_123").is_ok());
        assert!(validate_secret_fields("", "kyle", "", "tok_123").is_err());
        assert!(validate_secret_fields("api.example.com", "kyle", "", "").is_err());
        assert!(validate_secret_fields("api.example.com", "kyle", "", "line1\nline2").is_err());
        assert!(validate_secret_fields("bad\nhost", "kyle", "", "tok_123").is_err());

        // Trailing newline (common when pasting) is accepted cleanly.
        assert!(validate_secret_fields("api.example.com", "", "", "tok_123\n").is_ok());
        assert!(validate_secret_fields("api.example.com", "", "", "tok_123\u{2028}").is_ok());
        assert!(validate_secret_fields("api.example.com", "", "", "a\u{2028}b").is_err());

        // `remember` strips trailing newlines consistently with `save`, and
        // `check_passphrase` rejects CR as well as LF.
        assert!(check_passphrase("ok").is_ok());
        assert!(check_passphrase("bad\npass").is_err());
        assert!(check_passphrase("bad\rpass").is_err());
        assert!(check_passphrase("bad\u{2028}pass").is_err());
        remember(Query::new("mem-host", "u", ""), "tok_mem\r\n");
        assert_eq!(
            lookup(Query::new("mem-host", "u", "")).as_deref(),
            Some("tok_mem")
        );
        lock();

        // Reading entries with trailing line breaks strips them cleanly.
        let lines = vec![Line::Entry(vec![
            ("machine".into(), "api.cloudflare.com".into()),
            ("login".into(), "macros-analytics".into()),
            ("password".into(), "tok_abc\r\u{2028}".into()),
        ])];
        assert_eq!(
            find_password(
                &lines,
                Query::new("api.cloudflare.com", "macros-analytics", "")
            ),
            Some("tok_abc".into())
        );
        assert_eq!(
            lookup_exact_in_lines(&lines, "api.cloudflare.com", "macros-analytics", ""),
            Some("tok_abc".into())
        );

        // Mask length clamps to [8, 24] bullets and never leaks characters.
        assert_eq!(mask_secret_display(3).chars().count(), 8);
        assert_eq!(mask_secret_display(12).chars().count(), 12);
        assert_eq!(mask_secret_display(100).chars().count(), 24);
        assert!(mask_secret_display(10).chars().all(|c| c == '•'));

        let summary = SecretEntrySummary {
            host: "db.example.com".into(),
            user: "alice".into(),
            port: "5432".into(),
        };
        assert_eq!(summary.label(), "alice@db.example.com:5432");
    }

    /// Full cycle through real gpg: create, save, re-unlock, wrong passphrase,
    /// forget, change passphrase. Skipped where gpg isn't installed.
    #[test]
    fn gpg_store_cycle() {
        let gpg = resolve_gpg("");
        if Command::new(&gpg).arg("--version").output().is_err() {
            eprintln!("gpg not installed; skipping");
            return;
        }
        // Short path: gpg-agent's socket path must fit in sun_path.
        let dir = PathBuf::from(format!("/tmp/mai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("g");
        std::fs::create_dir_all(&home).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let file = dir.join("authinfo.gpg");
        let path = file.to_string_lossy().to_string();
        let h = || Some(home.clone());
        let q = Query::new;

        unlock(&path, "", "master", h()).unwrap();
        assert!(!file.exists(), "nothing written before the first save");
        assert_eq!(lookup(q("db", "kyle", "")), None);
        save(q("db", "kyle", "5432"), "s3cret pw").unwrap();
        save(q("mail", "", ""), "m").unwrap();
        save(q("db", "kyle", "5432"), "newer").unwrap();

        STORE.with_borrow_mut(|s| *s = None);
        assert_eq!(status(unlock(&path, "", "nope", h())), "wrong passphrase");
        unlock(&path, "", "master", h()).unwrap();
        assert_eq!(lookup(q("db", "kyle", "5432")).as_deref(), Some("newer"));
        assert_eq!(lookup(q("mail", "", "")).as_deref(), Some("m"));

        assert!(forget(q("db", "kyle", "5432")).unwrap());
        assert_eq!(lookup(q("db", "kyle", "5432")), None);
        STORE.with_borrow_mut(|s| *s = None);
        unlock(&path, "", "master", h()).unwrap();
        assert_eq!(
            lookup(q("db", "kyle", "5432")),
            None,
            "deleted from the file too"
        );
        assert!(!forget(q("db", "kyle", "5432")).unwrap());

        change_passphrase("master2").unwrap();
        STORE.with_borrow_mut(|s| *s = None);
        assert!(unlock(&path, "", "master", h()).is_err());
        unlock(&path, "", "master2", h()).unwrap();
        assert_eq!(lookup(q("mail", "", "")).as_deref(), Some("m"));

        STORE.with_borrow_mut(|s| *s = None);
        let _ = Command::new("gpgconf")
            .args(["--kill", "gpg-agent"])
            .env("GNUPGHOME", &home)
            .status();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_supports_reordered_machine_and_secret_alias() {
        let text = "# header\n\
                    login alice machine api.example.com password tok1\n\
                    machine db.example.com login bob secret tok2\n\
                    machine hash.example.com password #secret123\n\
                    default login anon password guest\n";
        let lines = parse(text);
        assert_eq!(lines[0], Line::Raw("# header".into()));
        assert_eq!(
            lines[4],
            Line::Raw("default login anon password guest".into())
        );
        let entries = summarize_lines(&lines);
        assert_eq!(
            entries,
            vec![
                SecretEntrySummary {
                    host: "api.example.com".into(),
                    user: "alice".into(),
                    port: "".into(),
                },
                SecretEntrySummary {
                    host: "db.example.com".into(),
                    user: "bob".into(),
                    port: "".into(),
                },
                SecretEntrySummary {
                    host: "hash.example.com".into(),
                    user: "".into(),
                    port: "".into(),
                },
            ]
        );
        assert_eq!(
            lookup_exact_in_lines(&lines, "api.example.com", "alice", ""),
            Some("tok1".into())
        );
        assert_eq!(
            lookup_exact_in_lines(&lines, "db.example.com", "bob", ""),
            Some("tok2".into())
        );
        assert_eq!(
            lookup_exact_in_lines(&lines, "hash.example.com", "", ""),
            Some("#secret123".into())
        );
        assert_eq!(parse(&serialize(&lines)), lines);
    }

    #[test]
    fn default_authinfo_path_matches_persistence_directory() {
        let mut settings = crate::settings::Settings::default();
        assert_eq!(
            default_authinfo_path(&settings),
            crate::runtime::persistence_directory().join("authinfo.gpg")
        );
        settings.set(
            "authinfo-file".to_string(),
            crate::settings::OptionValue::Str("/custom/secrets.gpg".into()),
        );
        assert_eq!(
            default_authinfo_path(&settings),
            PathBuf::from("/custom/secrets.gpg")
        );
    }

    #[test]
    fn authinfo_sync_debug_redacts_secrets() {
        let store = Store {
            path: PathBuf::from("/tmp/authinfo.gpg"),
            gpg: PathBuf::from("gpg"),
            gpg_command: String::new(),
            passphrase: "super-secret-master-pass".into(),
            lines: parse("machine api.openai.com login kyle password sk-secret-value\n"),
            gnupg_home: None,
            disk_stamp: None,
        };
        let sync = AuthinfoSync::Unlocked {
            store: StoreSnapshot { store },
            session: SessionSnapshot {
                lines: parse("machine temp.host password temp-secret-val\n"),
            },
        };
        let dbg = format!("{sync:?}");
        assert!(!dbg.contains("super-secret-master-pass"), "{dbg}");
        assert!(!dbg.contains("sk-secret-value"), "{dbg}");
        assert!(!dbg.contains("temp-secret-val"), "{dbg}");
        assert!(!dbg.contains("api.openai.com"), "{dbg}");
    }

    #[test]
    fn unlocked_vault_merges_external_disk_changes_without_clobbering() {
        let gpg = resolve_gpg("");
        if Command::new(&gpg).arg("--version").output().is_err() {
            eprintln!("gpg not installed; skipping");
            return;
        }
        let dir = PathBuf::from(format!("/tmp/mai-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("authinfo.gpg");

        // Vault A initializes and saves secret #1.
        let mut vault_a =
            UnlockedVault::unlock(file.clone(), String::new(), "master".into()).unwrap();
        vault_a
            .upsert_and_save("api.first.com", "alice", "", "pw-one")
            .unwrap();
        assert_eq!(vault_a.entries().len(), 1);

        // Vault B (simulating an editor or external writer) unlocks and adds secret #2.
        let mut vault_b =
            UnlockedVault::unlock(file.clone(), String::new(), "master".into()).unwrap();
        vault_b
            .upsert_and_save("api.second.com", "bob", "443", "pw-two")
            .unwrap();
        assert_eq!(vault_b.entries().len(), 2);

        // Vault A now saves secret #3 WITHOUT manually reloading first: it must
        // detect the disk update, reload secret #2, and keep all three secrets.
        vault_a
            .upsert_and_save("api.third.com", "carol", "", "pw-three")
            .unwrap();
        assert_eq!(vault_a.entries().len(), 3);
        assert_eq!(
            vault_a
                .lookup_exact("api.first.com", "alice", "")
                .as_deref(),
            Some("pw-one")
        );
        assert_eq!(
            vault_a
                .lookup_exact("api.second.com", "bob", "443")
                .as_deref(),
            Some("pw-two")
        );
        assert_eq!(
            vault_a
                .lookup_exact("api.third.com", "carol", "")
                .as_deref(),
            Some("pw-three")
        );

        // Re-decrypting from disk confirms all 3 entries are persisted.
        let vault_check =
            UnlockedVault::unlock(file.clone(), String::new(), "master".into()).unwrap();
        assert_eq!(vault_check.entries().len(), 3);

        // If another writer rotates the passphrase externally, Vault A must NOT
        // silently overwrite the file with its stale passphrase.
        let mut vault_rot =
            UnlockedVault::unlock(file.clone(), String::new(), "master".into()).unwrap();
        vault_rot.change_passphrase("new-master").unwrap();
        assert!(
            vault_a
                .upsert_and_save("api.fourth.com", "", "", "pw-four")
                .is_err(),
            "stale passphrase must fail reload instead of clobbering rotated file"
        );
        // Verify rotated file is still intact with all 3 secrets under new-master.
        let vault_after =
            UnlockedVault::unlock(file.clone(), String::new(), "new-master".into()).unwrap();
        assert_eq!(vault_after.entries().len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
