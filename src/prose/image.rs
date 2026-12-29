//! Pure-Rust image path utilities for Prose / Writer buffers:
//!
//! - Extension filtering matching the raster formats decoded by the `image`
//!   crate (`png`, `jpeg`, `gif`, `webp`).
//! - Relative-path formatting when an image is dragged/inserted into a saved
//!   Markdown buffer, with sensible fallback to `~/...` or an absolute path
//!   for unsaved buffers or unrelated distant directories.
//! - CommonMark destination formatting (`<...>` wrapping when a path contains
//!   spaces or parentheses, e.g. macOS screenshot filenames).
//! - Disk path resolution with `~/` expansion and percent-decoding fallback.

use std::path::{Component, Path, PathBuf};

/// Supported raster image extensions (matching `Cargo.toml`'s `image` crate features).
const SUPPORTED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// Maximum parent-directory hops (`../`) before falling back to `~/...` or an
/// absolute path when the document and image do not share a repository root.
const MAX_UNRELATED_PARENT_HOPS: usize = 2;

/// True when `path` has a supported raster image extension.
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|s| ext.eq_ignore_ascii_case(s))
        })
}

/// Format `image_path` as a Markdown image destination relative to `doc_path`
/// when appropriate, preferring clean forward-slash relative paths.
pub fn format_markdown_image_path(doc_path: Option<&Path>, image_path: &Path) -> String {
    let home = crate::runtime::home_dir();
    format_markdown_image_path_with_home(doc_path, image_path, home.as_deref())
}

/// Like [`format_markdown_image_path`], with an explicit `home_dir` for deterministic tests.
pub fn format_markdown_image_path_with_home(
    doc_path: Option<&Path>,
    image_path: &Path,
    home_dir: Option<&Path>,
) -> String {
    let img_norm = best_effort_canonical(image_path);

    if let Some(doc_dir) = doc_path.and_then(Path::parent)
        && !doc_dir.as_os_str().is_empty()
    {
        let doc_norm = best_effort_canonical(doc_dir);
        if let Some((rel, up_hops)) = relative_path(&doc_norm, &img_norm)
            && (up_hops <= MAX_UNRELATED_PARENT_HOPS || share_git_root(&doc_norm, &img_norm))
        {
            return path_to_markdown_slashes(&rel);
        }
    }

    if let Some(home) = home_dir {
        let home_norm = best_effort_canonical(home);
        if let Ok(stripped) = img_norm.strip_prefix(&home_norm)
            && !stripped.as_os_str().is_empty()
        {
            return format!("~/{}", path_to_markdown_slashes(stripped));
        }
    }

    path_to_markdown_slashes(&img_norm)
}

/// Format a standalone Markdown image snippet `![alt](src)`, wrapping `src` in
/// CommonMark angle brackets (`<...>`) when it contains whitespace or parens.
pub fn format_markdown_image(alt: &str, src: &str) -> String {
    let needs_brackets = src.is_empty()
        || src
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>'));
    if needs_brackets && !src.is_empty() {
        let escaped = src.replace('<', "%3C").replace('>', "%3E");
        format!("![{alt}](<{escaped}>)")
    } else {
        format!("![{alt}]({src})")
    }
}

/// Resolve a Markdown image `src` against the document's parent directory,
/// expanding `~/` and falling back to percent-decoding (`%20` → space) if the
/// literal path does not exist on disk.
pub fn resolve_image_path(doc_path: Option<&Path>, src: &str) -> Option<PathBuf> {
    if src.is_empty()
        || src.starts_with("http://")
        || src.starts_with("https://")
        || src.starts_with("data:")
    {
        return None;
    }
    let literal = resolve_single_candidate(doc_path, src);
    if literal.exists() || !src.contains('%') {
        return Some(literal);
    }
    if let Some(decoded) = percent_decode_path(src) {
        let alt = resolve_single_candidate(doc_path, &decoded);
        if alt.exists() {
            return Some(alt);
        }
    }
    Some(literal)
}

fn resolve_single_candidate(doc_path: Option<&Path>, src: &str) -> PathBuf {
    let expanded = PathBuf::from(crate::util::expand_tilde(src));
    if expanded.is_absolute() {
        return expanded;
    }
    if let Some(base) = doc_path.and_then(Path::parent)
        && !base.as_os_str().is_empty()
    {
        return base.join(expanded);
    }
    expanded
}

/// Decode UTF-8 `%XX` percent-escapes in a Markdown path destination.
pub fn percent_decode_path(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            changed = true;
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    if !changed {
        return None;
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Canonicalize `path` (or its longest existing ancestor, to handle unsaved or
/// non-existent paths and macOS `/var` → `/private/var` symlinks), falling back
/// to lexical normalization.
fn best_effort_canonical(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let mut cur = path;
    let mut tail = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(mut base) = std::fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return normalize_lexical(&base);
        }
        cur = parent;
    }
    normalize_lexical(path)
}

/// Normalize `.` and `..` components lexically without hitting the filesystem.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Compute a relative path from `base` to `target` along with the number of
/// leading `..` parent hops. Returns `None` when the paths have incompatible
/// roots (e.g. different Windows drive letters or one relative / one absolute).
fn relative_path(base: &Path, target: &Path) -> Option<(PathBuf, usize)> {
    let base_comps: Vec<Component<'_>> = base.components().collect();
    let target_comps: Vec<Component<'_>> = target.components().collect();

    if base_comps.is_empty() || target_comps.is_empty() {
        return None;
    }

    // Both must be absolute or both relative, with matching prefix/root.
    if base.is_absolute() != target.is_absolute() {
        return None;
    }
    if matches!(base_comps.first(), Some(Component::Prefix(_)))
        && base_comps.first() != target_comps.first()
    {
        return None;
    }

    let common = base_comps
        .iter()
        .zip(target_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();

    if common == 0 && base.is_absolute() {
        return None;
    }

    let up_hops = base_comps.len() - common;
    let mut rel = PathBuf::new();
    for _ in 0..up_hops {
        rel.push("..");
    }
    for comp in &target_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    Some((rel, up_hops))
}

/// True when `doc_dir` sits inside a git repository (`.git` dir or worktree
/// file) and `image_path` lies inside that same repository root.
fn share_git_root(doc_dir: &Path, image_path: &Path) -> bool {
    let mut cur = Some(doc_dir);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return image_path.starts_with(dir);
        }
        cur = dir.parent();
    }
    false
}

/// Convert a `Path` to a Markdown-friendly string using forward slashes.
fn path_to_markdown_slashes(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        s.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_supported_image_extensions_case_insensitively() {
        for ok in [
            "a.png",
            "B.PNG",
            "photo.jpg",
            "photo.JPEG",
            "anim.gif",
            "hero.webp",
        ] {
            assert!(is_supported_image_path(Path::new(ok)), "{ok} should match");
        }
        for bad in [
            "notes.md",
            "archive.tar.gz",
            "script.rs",
            "noext",
            "doc.pdf",
        ] {
            assert!(
                !is_supported_image_path(Path::new(bad)),
                "{bad} should not match"
            );
        }
    }

    #[test]
    fn prefers_relative_path_for_same_dir_subdir_and_nearby_sibling() {
        let doc = Path::new("/work/blog/posts/hello.md");
        let home = Path::new("/work");

        assert_eq!(
            format_markdown_image_path_with_home(
                Some(doc),
                Path::new("/work/blog/posts/hero.png"),
                Some(home),
            ),
            "hero.png"
        );
        assert_eq!(
            format_markdown_image_path_with_home(
                Some(doc),
                Path::new("/work/blog/posts/images/diagram.webp"),
                Some(home),
            ),
            "images/diagram.webp"
        );
        assert_eq!(
            format_markdown_image_path_with_home(
                Some(doc),
                Path::new("/work/blog/assets/chart.jpg"),
                Some(home),
            ),
            "../assets/chart.jpg"
        );
    }

    #[test]
    fn falls_back_to_tilde_or_absolute_for_distant_or_unsaved_buffers() {
        let home = Path::new("/Users/alice");
        let doc = Path::new("/Users/alice/repos/site/content/posts/2026/entry.md");
        let desktop_shot = Path::new("/Users/alice/Desktop/Screenshot 2026.png");

        assert_eq!(
            format_markdown_image_path_with_home(Some(doc), desktop_shot, Some(home)),
            "~/Desktop/Screenshot 2026.png"
        );
        assert_eq!(
            format_markdown_image_path_with_home(None, desktop_shot, Some(home)),
            "~/Desktop/Screenshot 2026.png"
        );
        assert_eq!(
            format_markdown_image_path_with_home(
                None,
                Path::new("/opt/shared/logo.png"),
                Some(home),
            ),
            "/opt/shared/logo.png"
        );
    }

    #[test]
    fn keeps_deep_relative_path_inside_same_git_repo() {
        let tmp = std::env::temp_dir().join(format!("macros-prose-img-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join(".git")).unwrap();
        std::fs::create_dir_all(tmp.join("a/b/c/d")).unwrap();
        std::fs::create_dir_all(tmp.join("assets")).unwrap();
        let doc = tmp.join("a/b/c/d/post.md");
        let img = tmp.join("assets/pic.png");
        std::fs::write(&doc, "").unwrap();
        std::fs::write(&img, "").unwrap();

        let formatted = format_markdown_image_path_with_home(Some(&doc), &img, None);
        assert_eq!(formatted, "../../../../assets/pic.png");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn formats_markdown_image_with_angle_brackets_for_spaces_and_parens() {
        assert_eq!(
            format_markdown_image("", "images/diagram.png"),
            "![](images/diagram.png)"
        );
        assert_eq!(
            format_markdown_image(
                "Chart",
                "images/Screenshot 2026-12-28 at 10.58\u{202f}PM.png"
            ),
            "![Chart](<images/Screenshot 2026-12-28 at 10.58\u{202f}PM.png>)"
        );
        assert_eq!(
            format_markdown_image("", "assets/diagram (1).png"),
            "![](<assets/diagram (1).png>)"
        );
    }

    #[test]
    fn percent_decodes_encoded_paths() {
        assert_eq!(
            percent_decode_path("images/my%20photo%20(1).png").as_deref(),
            Some("images/my photo (1).png")
        );
        assert_eq!(percent_decode_path("images/plain.png"), None);
    }
}
