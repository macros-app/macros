//! Working-tree-vs-HEAD line diff marks for the editor gutter.

use super::repo_rel_path;

/// Working-tree-vs-HEAD gutter marks (git-gutter / diff-hl) for `file`, diffing
/// the supplied `text` — the live buffer rope, so marks update before a save —
/// against the file's blob as committed at HEAD. Returns `(0-based line, mark)`
/// for changed lines only; an empty vec when `file` is outside a repo or its
/// parent can't be resolved.
///
/// A file not tracked at HEAD (brand new, or never committed) diffs against an
/// empty HEAD, so every line reads as `Added` — matching how diff-hl shows a new
/// file. Binary / non-UTF-8 HEAD blobs likewise fall back to "all added", which
/// is harmless for the text buffers this runs on.
pub(crate) fn git_diff_marks(
    file: &std::path::Path,
    text: &str,
) -> Vec<(usize, crate::editor::DiffMark)> {
    let Some(dir) = file.parent() else {
        return Vec::new();
    };
    let Ok(repo) = gix::discover(dir) else {
        return Vec::new();
    };
    let Some(rel) = repo_rel_path(&repo, file) else {
        return Vec::new();
    };
    // HEAD's blob for this path, or "" when it isn't tracked there (→ all added).
    let head_text = (|| -> Option<String> {
        let entry = repo.head_tree().ok()?.lookup_entry_by_path(rel).ok()??;
        String::from_utf8(entry.object().ok()?.data.clone()).ok()
    })()
    .unwrap_or_default();

    diff_line_marks(&head_text, text)
}

/// The pure core of [`git_diff_marks`]: a line-level diff of `head` → `text`
/// mapped to gutter marks. Insert → `Added`, Replace → `Modified`, Delete →
/// a single `Removed` on the line that now sits where the text was removed
/// (clamped to the last line for an end-of-file deletion). Split out so the
/// mapping is testable without a git repo.
pub(crate) fn diff_line_marks(head: &str, text: &str) -> Vec<(usize, crate::editor::DiffMark)> {
    use crate::editor::DiffMark;
    let new_total = text.lines().count();
    let diff = crate::diff::TextDiff::from_lines(head, text);
    let mut marks = Vec::new();
    for op in diff.ops() {
        let (tag, _old, new) = op.as_tag_tuple();
        match tag {
            crate::diff::DiffTag::Equal => {}
            crate::diff::DiffTag::Insert => {
                marks.extend((new.start..new.end).map(|l| (l, DiffMark::Added)));
            }
            crate::diff::DiffTag::Replace => {
                marks.extend((new.start..new.end).map(|l| (l, DiffMark::Modified)));
            }
            crate::diff::DiffTag::Delete => {
                let line = new.start.min(new_total.saturating_sub(1));
                marks.push((line, DiffMark::Removed));
            }
        }
    }
    marks
}
