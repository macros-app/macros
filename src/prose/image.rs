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

use sha2::{Digest as _, Sha256};

/// Default subdirectory beside a saved Markdown document for uploaded/relocated images.
pub const DEFAULT_PROSE_IMAGE_DIR: &str = "assets";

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

/// Result of placing an image file beside a saved Markdown document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedImage {
    /// Absolute (best-effort canonical) path written on disk.
    pub abs_path: PathBuf,
    /// Relative Markdown destination using forward slashes (e.g. `assets/shot.png`).
    pub markdown_src: String,
    /// Lowercase hex SHA-256 of the image bytes.
    pub sha256: String,
}

/// One staged image relocated into a document's asset directory on save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocatedImage {
    pub old_src: String,
    pub new_src: String,
    pub dest_path: PathBuf,
    pub sha256: String,
}

/// Sanitize a user-supplied or uploaded image filename into a safe single-segment
/// basename (no directory separators, NULs, control chars, or `..`).
pub fn sanitize_image_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('.');
    let mut cleaned: String = base
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
        })
        .collect();
    cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "image.png".into()
    } else {
        cleaned
    }
}

/// Sanitize a relative asset subdirectory name (e.g. `"assets"`, `"images/blog"`,
/// or `""` / `"."` for placing directly beside the document). Rejects absolute
/// paths and `..` components, falling back to [`DEFAULT_PROSE_IMAGE_DIR`].
pub fn sanitize_asset_dir(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return PathBuf::new();
    }
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return PathBuf::from(DEFAULT_PROSE_IMAGE_DIR);
            }
        }
    }
    out
}

/// Write `bytes` into `<doc_dir>/<asset_dir>/<sanitized_filename>`, creating
/// `<asset_dir>` if needed.
///
/// - If the target file already exists with identical bytes, it is reused.
/// - If it exists with different bytes, `-2`, `-3`, … suffixes are tried.
/// - Writes atomically via a temporary sibling file + rename.
pub fn place_image_beside_doc(
    doc_path: &Path,
    asset_dir: &str,
    filename: &str,
    bytes: &[u8],
) -> Result<PlacedImage, String> {
    let doc_dir = doc_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            format!(
                "document path '{}' has no parent directory",
                doc_path.display()
            )
        })?;
    let rel_dir = sanitize_asset_dir(asset_dir);
    let target_dir = if rel_dir.as_os_str().is_empty() {
        doc_dir.to_path_buf()
    } else {
        doc_dir.join(&rel_dir)
    };
    std::fs::create_dir_all(&target_dir)
        .map_err(|e| format!("create image dir {}: {e}", target_dir.display()))?;

    let safe_name = sanitize_image_filename(filename);
    let safe_path = Path::new(&safe_name);
    let stem = safe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    let ext = safe_path.extension().and_then(|s| s.to_str());

    let sha256 = hex_sha256(bytes);

    let mut chosen_name = safe_name.clone();
    let mut chosen_path = target_dir.join(&chosen_name);
    let mut reuse_existing = false;
    let mut suffix = 2u32;
    loop {
        if !chosen_path.exists() {
            break;
        }
        if let Ok(existing) = std::fs::read(&chosen_path)
            && existing == bytes
        {
            reuse_existing = true;
            break;
        }
        chosen_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem}-{suffix}.{e}"),
            _ => format!("{stem}-{suffix}"),
        };
        chosen_path = target_dir.join(&chosen_name);
        suffix = suffix.saturating_add(1);
    }

    if !reuse_existing {
        let tmp_name = format!(".{chosen_name}.tmp-{}-{}", std::process::id(), &sha256[..8]);
        let tmp_path = target_dir.join(tmp_name);
        std::fs::write(&tmp_path, bytes)
            .map_err(|e| format!("write temp image {}: {e}", tmp_path.display()))?;
        if let Err(e) = std::fs::rename(&tmp_path, &chosen_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("rename image {}: {e}", chosen_path.display()));
        }
    }

    let rel_path = if rel_dir.as_os_str().is_empty() {
        PathBuf::from(&chosen_name)
    } else {
        rel_dir.join(&chosen_name)
    };
    let abs_path = best_effort_canonical(&chosen_path);
    Ok(PlacedImage {
        abs_path,
        markdown_src: path_to_markdown_slashes(&rel_path),
        sha256,
    })
}

/// Relocate any standalone Markdown images in `markdown` that point inside
/// `staged_root` (e.g. multiplexer upload staging dir) into `<doc_dir>/<asset_dir>/`,
/// rewriting each link to its new relative path while preserving alt text.
///
/// Old staged files (and their now-empty nonce subdirectories) are cleaned up
/// best-effort after the destination file is written.
pub fn relocate_staged_images_in_markdown(
    markdown: &str,
    staged_root: &Path,
    doc_path: &Path,
    asset_dir: &str,
) -> (String, Vec<RelocatedImage>) {
    let Ok(canon_staged_root) = std::fs::canonicalize(staged_root) else {
        return (markdown.to_string(), Vec::new());
    };
    let parsed = crate::prose::parse::parse_markdown(markdown);
    let mut replacements: Vec<(std::ops::Range<usize>, String, RelocatedImage, PathBuf)> =
        Vec::new();

    for block in parsed.blocks {
        let crate::prose::parse::ProseBlock::Image { alt, src, range } = block else {
            continue;
        };
        let Some(resolved) = resolve_image_path(Some(doc_path), &src) else {
            continue;
        };
        if !resolved.is_file() {
            continue;
        }
        let canon_src = best_effort_canonical(&resolved);
        if !canon_src.starts_with(&canon_staged_root) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&canon_src) else {
            continue;
        };
        let filename = canon_src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("image.png");
        let Ok(placed) = place_image_beside_doc(doc_path, asset_dir, filename, &bytes) else {
            continue;
        };
        let new_line = format_markdown_image(&alt, &placed.markdown_src);
        let reloc = RelocatedImage {
            old_src: src,
            new_src: placed.markdown_src,
            dest_path: placed.abs_path,
            sha256: placed.sha256,
        };
        replacements.push((range, new_line, reloc, canon_src));
    }

    if replacements.is_empty() {
        return (markdown.to_string(), Vec::new());
    }

    let mut updated = markdown.to_string();
    for (range, new_line, _, _) in replacements.iter().rev() {
        if range.start <= range.end && range.end <= updated.len() {
            updated.replace_range(range.clone(), new_line);
        }
    }

    // Best-effort cleanup of relocated staged files & empty nonce dirs.
    let mut relocated = Vec::with_capacity(replacements.len());
    for (_, _, reloc, old_file) in replacements {
        if old_file != reloc.dest_path {
            let _ = std::fs::remove_file(&old_file);
            if let Some(parent) = old_file.parent()
                && parent != canon_staged_root
                && parent.starts_with(&canon_staged_root)
            {
                let _ = std::fs::remove_dir(parent);
            }
        }
        relocated.push(reloc);
    }

    (updated, relocated)
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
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

    #[test]
    fn place_image_beside_doc_deduplicates_and_avoids_collisions() {
        let tmp = std::env::temp_dir().join(format!("macros-prose-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let doc = tmp.join("post.md");
        std::fs::write(&doc, "# Hello\n").unwrap();

        let bytes_a = b"PNG-A-BYTES";
        let bytes_b = b"PNG-B-BYTES";

        let p1 =
            place_image_beside_doc(&doc, DEFAULT_PROSE_IMAGE_DIR, "shot.png", bytes_a).unwrap();
        assert_eq!(p1.markdown_src, "assets/shot.png");
        assert_eq!(std::fs::read(&p1.abs_path).unwrap(), bytes_a);

        // Identical bytes reuse existing path instead of creating shot-2.png.
        let p2 =
            place_image_beside_doc(&doc, DEFAULT_PROSE_IMAGE_DIR, "shot.png", bytes_a).unwrap();
        assert_eq!(p2.markdown_src, "assets/shot.png");
        assert_eq!(p2.abs_path, p1.abs_path);

        // Different bytes get a numeric suffix.
        let p3 =
            place_image_beside_doc(&doc, DEFAULT_PROSE_IMAGE_DIR, "shot.png", bytes_b).unwrap();
        assert_eq!(p3.markdown_src, "assets/shot-2.png");
        assert_eq!(std::fs::read(&p3.abs_path).unwrap(), bytes_b);

        // Path traversal in asset_dir or filename is neutralized.
        let p4 = place_image_beside_doc(&doc, "../../etc", "../../../evil.png", bytes_b).unwrap();
        assert_eq!(p4.markdown_src, "assets/evil.png");
        assert!(p4.abs_path.starts_with(best_effort_canonical(&tmp)));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn relocate_staged_images_rewrites_markdown_and_cleans_up_stage() {
        let tmp = std::env::temp_dir().join(format!("macros-prose-reloc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let staged_root = tmp.join("uploads");
        let staged_nonce = staged_root.join("deadbeef");
        let blog_dir = tmp.join("blog");
        std::fs::create_dir_all(&staged_nonce).unwrap();
        std::fs::create_dir_all(&blog_dir).unwrap();

        let staged_img = staged_nonce.join("Screen Shot 1.png");
        std::fs::write(&staged_img, b"FAKE-PNG-DATA").unwrap();
        let external_img = blog_dir.join("existing.png");
        std::fs::write(&external_img, b"EXISTING").unwrap();

        let doc = blog_dir.join("entry.md");
        let staged_str = staged_img.to_string_lossy();
        let md = format!("# Title\n\n![Architecture](<{staged_str}>)\n\n![Keep](existing.png)\n");

        let (updated, relocated) =
            relocate_staged_images_in_markdown(&md, &staged_root, &doc, DEFAULT_PROSE_IMAGE_DIR);

        assert_eq!(relocated.len(), 1);
        assert_eq!(relocated[0].new_src, "assets/Screen Shot 1.png");
        assert!(updated.contains("![Architecture](<assets/Screen Shot 1.png>)"));
        assert!(updated.contains("![Keep](existing.png)"));
        assert!(blog_dir.join("assets/Screen Shot 1.png").exists());
        assert!(!staged_img.exists(), "staged file should be cleaned up");
        assert!(
            !staged_nonce.exists(),
            "empty nonce dir should be cleaned up"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
