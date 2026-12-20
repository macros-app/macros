//! Remote path (`/ssh:host:/path`) parsing and manipulation.

use std::path::{Path, PathBuf};

/// The connection a remote path names: `[user@]host[#port]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Host {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

/// A parsed `/ssh:` (or `/scp:`) path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePath {
    /// `ssh` or `scp` — both are carried over ssh; kept so the path prints
    /// back the way it was written.
    pub method: &'static str,
    pub host: Host,
    /// The path on the host, normalized: absolute (`/…`) or home-relative
    /// (`~` / `~/…`), with `.`, empty and resolvable `..` segments removed.
    pub path: String,
}

const METHODS: [&str; 2] = ["ssh", "scp"];

impl Host {
    /// `user@host#port`, as it appears in a remote path.
    pub fn spec(&self) -> String {
        let mut s = String::new();
        if let Some(user) = &self.user {
            s.push_str(user);
            s.push('@');
        }
        if self.host.contains(':') {
            s.push('[');
            s.push_str(&self.host);
            s.push(']');
        } else {
            s.push_str(&self.host);
        }
        if let Some(port) = self.port {
            s.push('#');
            s.push_str(&port.to_string());
        }
        s
    }
}

impl Host {
    /// The interactive `ssh` command that reaches this host, for messages.
    pub(super) fn ssh_invocation(&self) -> String {
        let port = self.port.map_or_else(String::new, |p| format!("-p {p} "));
        let user = self
            .user
            .as_ref()
            .map_or_else(String::new, |u| format!("{u}@"));
        format!("ssh {port}{user}{}", self.host)
    }
}

impl RemotePath {
    /// `/ssh:user@host#port:` — everything before the host-side path.
    pub fn prefix(&self) -> String {
        format!("/{}:{}:", self.method, self.host.spec())
    }

    /// The same host with a different host-side `path` (normalized).
    pub fn with_path(&self, path: &str) -> RemotePath {
        RemotePath {
            method: self.method,
            host: self.host.clone(),
            path: normalize(path),
        }
    }

    /// The containing directory, or `None` at the host's root.
    pub fn parent(&self) -> Option<RemotePath> {
        let path = &self.path;
        if path == "/" {
            return None;
        }
        if path == "~" {
            return Some(self.with_path("~/.."));
        }
        let cut = path.rfind('/')?;
        let parent = if cut == 0 { "/" } else { &path[..cut] };
        // `~/..` has no lexical parent: go one more level up through the shell.
        if path.ends_with("/..") {
            return Some(self.with_path(&format!("{path}/..")));
        }
        Some(self.with_path(parent))
    }
}

impl std::fmt::Display for RemotePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.prefix(), self.path)
    }
}

/// Parse `s` as a remote path, or `None` if it isn't one (or is malformed —
/// an empty host, a host or user starting with `-` that ssh would read as an
/// option, a bad port).
pub fn parse(s: &str) -> Option<RemotePath> {
    let rest = s.strip_prefix('/')?;
    let (method, rest) = rest.split_once(':')?;
    let method = METHODS.into_iter().find(|m| *m == method)?;
    // `user@` is optional; the user can't contain `@`, `:` or `/`.
    let (user, rest) = match rest.split_once('@') {
        Some((user, after)) if !user.contains([':', '/', '[']) => (Some(user), after),
        _ => (None, rest),
    };
    // `[v6::addr]` or a plain host, up to the `:` that starts the path.
    let (host, rest) = if let Some(bracketed) = rest.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']')?;
        (host, after)
    } else {
        let end = rest.find([':', '#'])?;
        (&rest[..end], &rest[end..])
    };
    let (port, rest) = match rest.strip_prefix('#') {
        Some(after) => {
            let (port, after) = after.split_once(':')?;
            (Some(port.parse::<u16>().ok().filter(|p| *p != 0)?), after)
        }
        None => (None, rest.strip_prefix(':')?),
    };
    let ok_name = |n: &str, extra: &[char]| {
        !n.is_empty()
            && !n.starts_with('-')
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c) || extra.contains(&c))
    };
    if !ok_name(host, &[':', '%']) || user.is_some_and(|u| !ok_name(u, &['+'])) {
        return None;
    }
    Some(RemotePath {
        method,
        host: Host {
            user: user.map(str::to_string),
            host: host.to_string(),
            port,
        },
        path: normalize(rest),
    })
}

/// [`parse`] for a [`Path`].
pub fn parse_path(path: &Path) -> Option<RemotePath> {
    let s = path.to_str()?;
    // Cheap pre-check: nearly every path a caller asks about is local.
    if !s.starts_with("/ssh:") && !s.starts_with("/scp:") {
        return None;
    }
    parse(s)
}

/// Whether `path` names a file on another host.
pub fn is_remote(path: &Path) -> bool {
    parse_path(path).is_some()
}

/// `path` in its canonical spelling when it is remote (so two spellings of
/// one remote file share a buffer); unchanged otherwise.
pub fn canonical(path: &Path) -> Option<PathBuf> {
    parse_path(path).map(|r| PathBuf::from(r.to_string()))
}

/// The directory containing `path`, remote-aware: a remote file's parent keeps
/// its `/ssh:host:` prefix (`Path::parent` would cut `/ssh:host:/x` to
/// `/ssh:host:`). `None` at a root.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    match parse_path(path) {
        Some(remote) => remote.parent().map(|p| PathBuf::from(p.to_string())),
        None => path.parent().map(Path::to_path_buf),
    }
}

/// Lexically normalize a host-side path: empty → `~` (TRAMP's `/ssh:host:` is
/// the home directory), relative → under `~`, duplicate slashes and `.`
/// dropped, `..` folded where the parent is known.
fn normalize(path: &str) -> String {
    let (root, rest) = if let Some(rest) = path.strip_prefix('/') {
        ("/", rest)
    } else if path == "~" {
        ("~", "")
    } else if let Some(rest) = path.strip_prefix("~/") {
        ("~", rest)
    } else {
        ("~", path)
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => match parts.last() {
                Some(&last) if last != ".." => {
                    parts.pop();
                }
                // `/..` is `/`; `~/..` needs the shell to know where home is.
                _ if root == "/" => {}
                _ => parts.push(".."),
            },
            seg => parts.push(seg),
        }
    }
    match (root, parts.is_empty()) {
        ("/", _) => format!("/{}", parts.join("/")),
        (_, true) => "~".to_string(),
        _ => format!("~/{}", parts.join("/")),
    }
}
