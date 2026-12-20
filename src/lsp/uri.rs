//! `file://` URI <-> filesystem path conversion and normalization.

use std::path::Path;

/// Convert a `file://` URI to a filesystem path string (inverse of
/// [`path_to_uri`] for local paths), percent-decoding the path — servers like
/// rust-analyzer encode spaces and non-ASCII (`%20`, `%C3%A9`, …).
pub fn uri_to_path(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file://") else {
        return uri.to_string();
    };
    let path = crate::util::percent_decode_lossy(rest);
    // Windows drive form: `file:///C:/…` → `C:/…`.
    #[cfg(windows)]
    if let Some(drive) = path.strip_prefix('/') {
        let mut chars = drive.chars();
        if let (Some(letter), Some(':')) = (chars.next(), chars.next())
            && letter.is_ascii_alphabetic()
        {
            return drive.to_string();
        }
    }
    path
}

/// Convert a filesystem path to a `file://` URI, percent-encoding exactly what
/// the `url` crate's `Url::from_file_path` encodes (controls, non-ASCII, space,
/// `"`, `#`, `%`, `<`, `>`, `?`, `` ` ``, `{`, `}`) — most servers (rust-analyzer,
/// gopls, …) build their URIs that way, and diagnostics are keyed by URI, so a
/// stricter encoding (e.g. `@` → `%40`) would never match. On Windows, `\`
/// separators become `/` and the drive path gains the leading slash
/// (`file:///C:/…`).
pub fn path_to_uri(path: &Path) -> String {
    let path = path.to_string_lossy();
    let mut out = String::with_capacity(path.len() + 8);
    out.push_str("file://");
    if !path.starts_with('/') {
        out.push('/'); // Windows drive form, e.g. `C:\…`
    }
    for &b in path.as_bytes() {
        match b {
            b'\\' if cfg!(windows) => out.push('/'),
            0x00..=0x20
            | 0x7F..
            | b'"'
            | b'#'
            | b'%'
            | b'<'
            | b'>'
            | b'?'
            | b'`'
            | b'{'
            | b'}'
            | b'\\' => out.push_str(&format!("%{b:02X}")),
            _ => out.push(b as char),
        }
    }
    out
}

/// Canonicalise a server-sent URI so it compares equal to ours: a `file://`
/// URI is decoded and re-encoded with [`path_to_uri`]'s rules (servers differ
/// on what they escape — `%40` vs `@`, `%3A` vs `:`, hex case). Other schemes
/// pass through unchanged.
pub fn normalize_uri(uri: &str) -> String {
    if uri.starts_with("file://") {
        path_to_uri(Path::new(&uri_to_path(uri)))
    } else {
        uri.to_string()
    }
}
