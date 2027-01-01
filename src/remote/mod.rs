//! Remote files over ssh (TRAMP-style): `/ssh:[user@]host[#port]:/path`.
//!
//! A remote path is an ordinary [`Path`] spelled with the TRAMP prefix, so it
//! rides through buffers, `buffer-file-name` and Scheme unchanged; the file
//! operations that must touch it (visit, save, revert, list, dired's
//! copy/rename/delete) check [`parse_path`] and come here instead of `std::fs`.
//!
//! **Transport.** Every operation runs the system `ssh` (so `~/.ssh/config`,
//! the agent, keys, jump hosts and known-hosts all just work) with
//! `BatchMode=yes` — macros never sees or prompts for a password; a host that
//! needs one fails with a message saying to set up a key or agent. On Unix the
//! connection is shared (`ControlMaster=auto` + `ControlPersist`) through a
//! socket in a private per-user directory, so only the first operation pays
//! for the handshake.
//!
//! **No injection.** ssh hands its command line to the remote user's login
//! shell, which may be bash, zsh, fish or csh — each with its own quoting. So
//! the login shell only ever sees one fixed, quote-free string
//! ([`login_command`]): `/bin/sh` reads the real script from the first bytes
//! of stdin (`dd` of an exact length) and `eval`s it, and the file's bytes (on
//! a write) follow on the same stdin. Paths go into that script with POSIX
//! single-quote quoting ([`sh_quote`]), which `/bin/sh` parses the same way
//! everywhere.
//!
//! **Off the UI thread, cancellable.** Callers run these blocking functions on
//! a background thread (see [`spawn`]) or the Scheme engine thread. `C-g`
//! calls [`cancel`], which kills every ssh still running for that editor's
//! [`RemoteScope`]; the operation then fails as [`io::ErrorKind::Interrupted`].
//! While a host has no live master connection, "Connecting to host…" is
//! published to that editor's status channel ([`subscribe`]).
//!
//! **Saves keep the local guarantees** (see `crate::save`): the write lands in
//! a temp file next to the target and is `mv`ed over it (keeping the mode;
//! written in place for a hard-linked file or one owned by someone else), and
//! it is refused when the file changed on the host since the buffer read it —
//! the check runs on the host, in the same script as the write.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

mod path;
mod script;
mod ssh;

pub use path::{Host, RemotePath, canonical, is_remote, parent_of, parse, parse_path};
#[cfg(any(target_os = "macos", test))]
pub(crate) use script::sh_quote;
use script::{EXIT_CHANGED, command_script, kind_script, list_script, read_script, write_script};
#[cfg(test)]
pub use script::{login_command, sh_path};
#[cfg(all(test, unix))]
use ssh::NEXT_OP;
#[cfg(all(test, unix))]
pub(crate) use ssh::TEST_HOST;
use ssh::script_error;
pub use ssh::{RemoteScope, cancel, exec, report, set_thread_scope, spawn, subscribe};
#[cfg(test)]
use ssh::{ssh_command, ssh_failure};

// --- File operations -------------------------------------------------------------

/// What a buffer's text is based on: the file's stamp and a hash of its bytes
/// when read or written (`None`: the file didn't exist).
type Baseline = Option<(String, u64)>;

fn baselines() -> &'static Mutex<HashMap<String, Baseline>> {
    static BASE: OnceLock<Mutex<HashMap<String, Baseline>>> = OnceLock::new();
    BASE.get_or_init(Default::default)
}

use crate::util::content_hash;

/// A buffer now holds `contents`, which is what `remote` held at `stamp`
/// (`None`: it didn't exist). The next checked save refuses to overwrite a
/// file that has changed since.
pub fn note_synced(remote: &RemotePath, stamp: Option<&str>, contents: &[u8]) {
    let entry = stamp.map(|s| (s.to_string(), content_hash(contents)));
    baselines()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(remote.to_string(), entry);
}

/// Forget what `path`'s buffer was based on, so its next save overwrites
/// whatever is there (the user answered "save over it anyway").
pub fn forget_baseline(path: &Path) {
    if let Some(remote) = parse_path(path) {
        baselines()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&remote.to_string());
    }
}

/// The error a checked save fails with when the file changed on the host
/// since its buffer read it.
#[derive(Debug)]
pub struct ChangedOnDisk;

impl std::fmt::Display for ChangedOnDisk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("changed on the remote host since it was read")
    }
}

impl std::error::Error for ChangedOnDisk {}

/// Whether `err` is a refused save ([`ChangedOnDisk`]).
pub fn is_changed_on_disk(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<ChangedOnDisk>())
}

/// A file's bytes and the stamp they were read at.
pub struct Fetched {
    pub bytes: Vec<u8>,
    pub stamp: String,
}

/// Read a remote file. `NotFound` / `IsADirectory` errors say which.
pub fn read_file(remote: &RemotePath) -> io::Result<Fetched> {
    let out = exec(&remote.host, &read_script(&remote.path), &[])?;
    if out.code != 0 {
        return Err(script_error(&out, &remote.to_string()));
    }
    let mut stdout = out.stdout;
    let line_end = stdout
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| io::Error::other("unexpected output from the remote shell"))?;
    let bytes = stdout.split_off(line_end + 1);
    let stamp = String::from_utf8_lossy(&stdout[..line_end]).into_owned();
    Ok(Fetched { bytes, stamp })
}

/// Read a file and record it as a buffer's baseline (visit / revert).
pub fn read_for_buffer(remote: &RemotePath) -> io::Result<Vec<u8>> {
    match read_file(remote) {
        Ok(read) => {
            note_synced(remote, Some(&read.stamp), &read.bytes);
            Ok(read.bytes)
        }
        Err(err) => {
            if err.kind() == io::ErrorKind::NotFound {
                note_synced(remote, None, &[]);
            }
            Err(err)
        }
    }
}

/// Write `contents` to a remote file atomically. With `checked`, refuse (with
/// [`ChangedOnDisk`]) when the file changed since the buffer's baseline, and
/// record the written text as the new baseline — a buffer save. Unchecked, the
/// write records nothing (a script's `write-file`, like the local one).
pub fn write_file(remote: &RemotePath, contents: &[u8], checked: bool) -> io::Result<()> {
    let key = remote.to_string();
    let baseline = || {
        baselines()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    };
    let mut expect = match checked.then(baseline).flatten() {
        None => "*".to_string(),
        Some(None) => "none".to_string(),
        Some(Some((stamp, _))) => stamp,
    };
    invalidate_listings(&remote.host);
    // At most one retry: the stamp moved but the bytes didn't (a `touch`).
    for _ in 0..2 {
        let out = exec(&remote.host, &write_script(&remote.path, &expect), contents)?;
        let stamp = String::from_utf8_lossy(&out.stdout).trim().to_string();
        match out.code {
            0 => {
                if checked {
                    note_synced(remote, Some(&stamp), contents);
                }
                return Ok(());
            }
            EXIT_CHANGED => {
                let known_hash = baseline().flatten().map(|(_, hash)| hash);
                let same = match known_hash {
                    Some(hash) => read_file(remote)
                        .is_ok_and(|now| content_hash(&now.bytes) == hash && now.stamp == stamp),
                    None => false,
                };
                if !same {
                    return Err(io::Error::other(ChangedOnDisk));
                }
                expect = stamp;
            }
            _ => return Err(script_error(&out, &key)),
        }
    }
    Err(io::Error::other(ChangedOnDisk))
}

/// One directory entry: its full remote path (`/` appended for directories).
type Listing = Vec<String>;

/// Recent listings, so typing a completion pattern doesn't relist the same
/// directory on every keystroke.
fn listings() -> &'static Mutex<HashMap<String, (Instant, Listing)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Listing)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

const LISTING_TTL: Duration = Duration::from_secs(5);

fn invalidate_listings(host: &Host) {
    let prefix_of = |key: &str| parse(key).is_some_and(|r| &r.host == host);
    listings()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|key, _| !prefix_of(key));
}

/// The entries of a remote directory as full paths, directories ending in `/`,
/// sorted (the shape of the local `list-directory`).
pub fn list_dir(remote: &RemotePath) -> io::Result<Listing> {
    let key = remote.to_string();
    if let Some((at, listing)) = listings()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        && at.elapsed() < LISTING_TTL
    {
        return Ok(listing.clone());
    }
    let out = exec(&remote.host, &list_script(&remote.path), &[])?;
    if out.code != 0 {
        return Err(script_error(&out, &key));
    }
    let base = if key.ends_with('/') {
        key.clone()
    } else {
        format!("{key}/")
    };
    let mut entries: Listing = out
        .stdout
        .split(|&b| b == 0)
        .filter_map(|rec| {
            let rec = std::str::from_utf8(rec).ok()?;
            let (kind, name) = rec.split_once('/')?;
            (!name.is_empty()).then(|| match kind {
                "d" => format!("{base}{name}/"),
                _ => format!("{base}{name}"),
            })
        })
        .collect();
    entries.sort();
    listings()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), entries.clone()));
    Ok(entries)
}

/// What a remote path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Missing,
    File,
    Dir,
}

/// Classify a remote path, from a recent listing of its directory when there
/// is one (no round trip).
pub fn kind(remote: &RemotePath) -> io::Result<Kind> {
    if let Some(parent) = remote.parent() {
        let key = parent.to_string();
        if let Some((at, listing)) = listings()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            && at.elapsed() < LISTING_TTL
        {
            let full = remote.to_string();
            return Ok(if listing.iter().any(|e| *e == format!("{full}/")) {
                Kind::Dir
            } else if listing.contains(&full) {
                Kind::File
            } else {
                Kind::Missing
            });
        }
    }
    let out = exec(&remote.host, &kind_script(&remote.path), &[])?;
    if out.code != 0 {
        return Err(script_error(&out, &remote.to_string()));
    }
    Ok(match out.stdout.first() {
        Some(b'd') => Kind::Dir,
        Some(b'f') => Kind::File,
        _ => Kind::Missing,
    })
}

/// Run `program args…` on the host the remote paths in `args` name (their
/// prefixes stripped; other arguments passed as-is). The shape of
/// `call-process-full`: `(exit code, stdout, stderr)`. All remote arguments
/// must be on one host.
pub fn run_program(program: &str, args: &[String]) -> io::Result<(i32, String, String)> {
    let mut host: Option<Host> = None;
    let mut plain = Vec::with_capacity(args.len());
    for arg in args {
        match parse(arg) {
            Some(remote) => {
                if host.as_ref().is_some_and(|h| *h != remote.host) {
                    return Err(io::Error::other(
                        "files are on different hosts — copying between hosts isn't supported",
                    ));
                }
                host = Some(remote.host);
                plain.push(remote.path);
            }
            None if arg.starts_with('/') || arg.starts_with('~') => {
                return Err(io::Error::other(format!(
                    "{arg} is a local path, the others are remote — copying between hosts isn't supported"
                )));
            }
            None => plain.push(arg.clone()),
        }
    }
    let host = host.ok_or_else(|| io::Error::other("no remote path in the arguments"))?;
    invalidate_listings(&host);
    let out = exec(&host, &command_script(program, &plain), &[])?;
    Ok((
        out.code,
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.stderr,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    pub(super) use super::TEST_HOST as LOCAL_HOST;

    #[test]
    fn parses_tramp_paths() {
        let r = parse("/ssh:me@example.com#2222:/etc/hosts").unwrap();
        assert_eq!(r.method, "ssh");
        assert_eq!(r.host.user.as_deref(), Some("me"));
        assert_eq!(r.host.host, "example.com");
        assert_eq!(r.host.port, Some(2222));
        assert_eq!(r.path, "/etc/hosts");
        assert_eq!(r.to_string(), "/ssh:me@example.com#2222:/etc/hosts");

        let r = parse("/scp:box:/srv/a b/c.txt").unwrap();
        assert_eq!(r.method, "scp");
        assert_eq!((r.host.user.clone(), r.host.port), (None, None));
        assert_eq!(r.path, "/srv/a b/c.txt");

        // Empty and relative paths are in the home directory.
        assert_eq!(parse("/ssh:box:").unwrap().path, "~");
        assert_eq!(parse("/ssh:box:notes.org").unwrap().path, "~/notes.org");
        assert_eq!(parse("/ssh:box:~/x//y/./z/../w").unwrap().path, "~/x/y/w");
        assert_eq!(parse("/ssh:box:/a/../../b/").unwrap().path, "/b");
        assert_eq!(parse("/ssh:box:~/../x").unwrap().path, "~/../x");

        // IPv6, in brackets.
        let r = parse("/ssh:root@[fe80::1%en0]#22:/").unwrap();
        assert_eq!(r.host.host, "fe80::1%en0");
        assert_eq!(r.to_string(), "/ssh:root@[fe80::1%en0]#22:/");
    }

    #[test]
    fn rejects_non_remote_and_malformed_paths() {
        for bad in [
            "/etc/hosts",
            "ssh:box:/x",
            "/ftp:box:/x",
            "/ssh:",
            "/ssh::/x",                    // no host
            "/ssh:box",                    // no path separator
            "/ssh:-oProxyCommand=evil:/x", // would be an ssh option
            "/ssh:-l:/x",
            "/ssh:-me@box:/x",
            "/ssh:box#0:/x",
            "/ssh:box#99999:/x",
            "/ssh:box#22x:/x",
            "/ssh:bo x:/x",
            "/ssh:box;rm:/x",
            "/ssh:me$(id)@box:/x",
        ] {
            assert_eq!(parse(bad), None, "{bad} should not parse");
        }
        assert!(!is_remote(Path::new("/home/me/ssh:notes")));
    }

    #[test]
    fn parents_keep_the_host_prefix() {
        let parent = |s: &str| parent_of(Path::new(s)).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(parent("/ssh:box:/a/b").as_deref(), Some("/ssh:box:/a"));
        assert_eq!(parent("/ssh:box:/a").as_deref(), Some("/ssh:box:/"));
        assert_eq!(parent("/ssh:box:/"), None);
        assert_eq!(parent("/ssh:box:~/x").as_deref(), Some("/ssh:box:~"));
        assert_eq!(parent("/ssh:box:~").as_deref(), Some("/ssh:box:~/.."));
        assert_eq!(parent("/local/x").as_deref(), Some("/local"));
    }

    #[test]
    fn quoting_is_one_inert_word() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_path("~"), "\"$HOME\"");
        assert_eq!(sh_path("~/a b"), "\"$HOME\"'/a b'");
        assert_eq!(sh_path("/x/~/y"), "'/x/~/y'");
        // The login-shell command is fixed text with nothing a shell other
        // than /bin/sh would interpret differently.
        let cmd = login_command(1234);
        assert!(!cmd.contains(['\\', '!', '\n', '`']), "{cmd}");
        assert!(cmd.contains("count=1234"));
    }

    #[test]
    fn ssh_command_is_batch_mode_and_ends_options_before_the_host() {
        let host = parse("/ssh:me@box#2200:/x").unwrap().host;
        let cmd = ssh_command(&host, "REMOTE");
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(cmd.get_program(), "ssh");
        assert!(args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(args.windows(2).any(|w| w == ["-p", "2200"]));
        assert!(args.windows(2).any(|w| w == ["-l", "me"]));
        assert_eq!(args[args.len() - 3..], ["--", "box", "REMOTE"]);
        #[cfg(unix)]
        assert!(args.iter().any(|a| a == "ControlMaster=auto"));
    }

    #[test]
    fn ssh_failures_say_how_to_fix_them() {
        let host = parse("/ssh:me@box#2200:/x").unwrap().host;
        let auth = ssh_failure(&host, "me@box: Permission denied (publickey).").to_string();
        assert!(auth.contains("ssh-add"), "{auth}");
        let key = ssh_failure(&host, "Host key verification failed.").to_string();
        assert!(key.contains("`ssh -p 2200 me@box`"), "{key}");
    }

    #[cfg(unix)]
    mod local {
        use super::super::*;
        use super::LOCAL_HOST;
        use std::path::PathBuf;
        use std::sync::atomic::Ordering;

        /// Paths no shell may misread: spaces, quotes, globs, `$()`,
        /// backticks, `;`, `|`, `&`, newlines, a leading dash.
        const NASTY: &[&str] = &[
            "with space.txt",
            "it's.txt",
            "dq\"uote.txt",
            "$(touch PWNED).txt",
            "`touch PWNED`.txt",
            "semi;touch PWNED.txt",
            "pipe|touch PWNED.txt",
            "amp&touch PWNED&.txt",
            "glob*?[x].txt",
            "back\\slash.txt",
            "new\nline.txt",
            "-dash.txt",
            "'; touch PWNED; '.txt",
            "$HOME.txt",
            "%s%n.txt",
        ];

        fn scratch(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "macros-remote-{tag}-{}-{}",
                std::process::id(),
                NEXT_OP.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn remote(path: &Path) -> RemotePath {
            parse(&format!("/ssh:{LOCAL_HOST}:{}", path.display())).unwrap()
        }

        #[test]
        fn read_write_round_trips_nasty_names_without_injection() {
            let dir = scratch("nasty");
            for name in NASTY {
                let file = dir.join(name);
                let r = remote(&file);
                let body: Vec<u8> = format!("body of {name}\n\0binary\x01\r\n").into_bytes();
                write_file(&r, &body, false).unwrap();
                assert_eq!(std::fs::read(&file).unwrap(), body, "{name}");
                let read = read_file(&r).unwrap();
                assert_eq!(read.bytes, body, "{name}");
                assert!(!read.stamp.is_empty());
            }
            let listed = list_dir(&remote(&dir)).unwrap();
            for name in NASTY {
                let full = format!("{}/{name}", remote(&dir));
                assert!(listed.contains(&full), "{name} missing from {listed:?}");
            }
            assert!(!dir.join("PWNED").exists());
            assert!(!Path::new("PWNED").exists());
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn read_reports_missing_and_directories() {
            let dir = scratch("kinds");
            let missing = read_file(&remote(&dir.join("nope"))).err().unwrap();
            assert_eq!(missing.kind(), io::ErrorKind::NotFound);
            let is_dir = read_file(&remote(&dir)).err().unwrap();
            assert_eq!(is_dir.kind(), io::ErrorKind::IsADirectory);
            std::fs::write(dir.join("f"), "x").unwrap();
            std::fs::create_dir(dir.join("sub")).unwrap();
            assert_eq!(kind(&remote(&dir.join("f"))).unwrap(), Kind::File);
            assert_eq!(kind(&remote(&dir.join("sub"))).unwrap(), Kind::Dir);
            assert_eq!(kind(&remote(&dir.join("zz"))).unwrap(), Kind::Missing);
            let listed = list_dir(&remote(&dir)).unwrap();
            assert_eq!(
                listed,
                vec![
                    format!("{}/f", remote(&dir)),
                    format!("{}/sub/", remote(&dir))
                ]
            );
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn writes_keep_mode_follow_symlinks_and_leave_no_temp_files() {
            use std::os::unix::fs::PermissionsExt;
            let dir = scratch("mode");
            let file = dir.join("script.sh");
            std::fs::write(&file, "old").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o750)).unwrap();
            write_file(&remote(&file), b"new", false).unwrap();
            let meta = std::fs::metadata(&file).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o750);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");

            let link = dir.join("link");
            std::os::unix::fs::symlink("script.sh", &link).unwrap();
            write_file(&remote(&link), b"through", false).unwrap();
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "through");

            let leftovers: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains("macros-save"))
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn checked_saves_refuse_to_clobber_external_changes() {
            let dir = scratch("check");
            let file = dir.join("f.txt");
            let r = remote(&file);
            std::fs::write(&file, "one\n").unwrap();
            assert_eq!(read_for_buffer(&r).unwrap(), b"one\n");
            // Our own save is the new baseline.
            write_file(&r, b"mine\n", true).unwrap();
            write_file(&r, b"mine again\n", true).unwrap();
            // Someone else rewrites it (a different size, so the stamp moves
            // even within one mtime second).
            std::fs::write(&file, "theirs, longer\n").unwrap();
            let err = write_file(&r, b"clobber\n", true).unwrap_err();
            assert!(is_changed_on_disk(&err), "{err}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs, longer\n");
            // "Save over it anyway" forgets the baseline.
            forget_baseline(Path::new(&r.to_string()));
            write_file(&r, b"forced\n", true).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "forced\n");
            // Rewritten with the same bytes (new inode): not a change.
            std::fs::remove_file(&file).unwrap();
            std::fs::write(&file, "forced\n").unwrap();
            write_file(&r, b"after touch\n", true).unwrap();
            // A deleted file is simply recreated.
            std::fs::remove_file(&file).unwrap();
            write_file(&r, b"recreated\n", true).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "recreated\n");
            // Visited as new, then created by someone else: a change.
            let new = remote(&dir.join("new.txt"));
            assert!(read_for_buffer(&new).is_err());
            std::fs::write(dir.join("new.txt"), "theirs").unwrap();
            assert!(is_changed_on_disk(
                &write_file(&new, b"x", true).unwrap_err()
            ));
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn programs_run_with_quoted_remote_arguments() {
            let dir = scratch("prog");
            let src = dir.join("a $(touch PWNED) b");
            std::fs::write(&src, "x").unwrap();
            let dest = dir.join("c'd");
            let (code, _, err) =
                run_program("mv", &[remote(&src).to_string(), remote(&dest).to_string()]).unwrap();
            assert_eq!(code, 0, "{err}");
            assert!(dest.exists() && !src.exists());
            assert!(!dir.join("PWNED").exists());
            // Mixing local and remote paths is refused, not guessed at.
            assert!(run_program("cp", &[remote(&dest).to_string(), "/tmp/x".into()]).is_err());
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn rc_file_noise_before_the_sentinel_is_skipped() {
            let host = Host {
                user: None,
                host: LOCAL_HOST.into(),
                port: None,
            };
            let out = exec(
                &host,
                "echo NOISE; printf '\\001macros-ok\\n'; echo real",
                &[],
            )
            .unwrap();
            assert_eq!(out.stdout, b"real\n");
        }
    }
}
