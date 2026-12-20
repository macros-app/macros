//! Git-format unified diff and `gix-show` backends.

use super::git_date;

// --- gix diff generation (git-format unified diffs without a subprocess) -----
// Backs `gix-diff` (index↔worktree) and `gix-diff-cached` (HEAD↔index). The
// output is `git diff`-format text so magit's `build-diff-map`/`parse-diff`
// parse it unchanged AND it round-trips through `git apply --cached` (hunk
// staging reuses the same text) — see the `gix_diff` round-trip test.

/// Split `data` into lines that retain their trailing newline (the final line
/// may lack one) — the exact tokenization gix-imara-diff uses, so our line
/// indices line up with the hunk ranges it returns.
pub(crate) fn diff_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let n = rest
            .iter()
            .position(|&b| b == b'\n')
            .map_or(rest.len(), |i| i + 1);
        let (line, r) = rest.split_at(n);
        out.push(line);
        rest = r;
    }
    out
}

/// Emit one hunk line: `prefix` + content, adding git's
/// `\ No newline at end of file` marker when the source line has no terminator
/// (imara's printer omits it — the round-trip footgun).
pub(crate) fn diff_emit_line(out: &mut String, prefix: char, line: &[u8]) {
    out.push(prefix);
    out.push_str(&String::from_utf8_lossy(line));
    if !line.ends_with(b"\n") {
        out.push('\n');
        out.push_str("\\ No newline at end of file\n");
    }
}

/// A unified `@@` range field: git omits `,1` and writes `start,0` for an empty
/// side (pure insertion/deletion).
pub(crate) fn diff_hunk_range(start0: u32, len: u32) -> String {
    if len == 1 {
        format!("{}", start0 + 1)
    } else if len == 0 {
        format!("{},0", start0)
    } else {
        format!("{},{}", start0 + 1, len)
    }
}

/// The unified hunks (everything after the file header) for `old` → `new`, or
/// `None` when identical. Context = 3, hunks within 2*context merged — matching
/// `git diff` closely enough for both display and `git apply`.
pub(crate) fn diff_hunks(old: &[u8], new: &[u8]) -> Option<String> {
    use gix::diff::blob::{Algorithm, Diff, InternedInput};
    let input = InternedInput::new(old, new);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let hunks: Vec<gix::diff::blob::Hunk> = diff.hunks().collect();
    if hunks.is_empty() {
        return None;
    }
    let old_lines = diff_lines(old);
    let new_lines = diff_lines(new);
    let ctx = 3u32;
    let mut out = String::new();
    let mut i = 0;
    while i < hunks.len() {
        // Merge hunks whose gap is within 2*context into one displayed hunk.
        let mut j = i;
        while j + 1 < hunks.len()
            && hunks[j + 1]
                .before
                .start
                .saturating_sub(hunks[j].before.end)
                <= 2 * ctx
        {
            j += 1;
        }
        let bs = hunks[i].before.start.saturating_sub(ctx);
        let be = (hunks[j].before.end + ctx).min(old_lines.len() as u32);
        let a0 = hunks[i].after.start.saturating_sub(ctx);
        let ae = (hunks[j].after.end + ctx).min(new_lines.len() as u32);
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            diff_hunk_range(bs, be - bs),
            diff_hunk_range(a0, ae - a0)
        ));
        let mut bpos = bs;
        for h in &hunks[i..=j] {
            for k in bpos..h.before.start {
                diff_emit_line(&mut out, ' ', old_lines[k as usize]);
            }
            for k in h.before.start..h.before.end {
                diff_emit_line(&mut out, '-', old_lines[k as usize]);
            }
            for k in h.after.start..h.after.end {
                diff_emit_line(&mut out, '+', new_lines[k as usize]);
            }
            bpos = h.before.end;
        }
        for k in bpos..be {
            diff_emit_line(&mut out, ' ', old_lines[k as usize]);
        }
        i = j + 1;
    }
    Some(out)
}

/// git's octal mode string for a committed-tree entry.
pub(crate) fn tree_mode_str(mode: gix::objs::tree::EntryMode) -> &'static str {
    use gix::objs::tree::EntryKind;
    match mode.kind() {
        EntryKind::BlobExecutable => "100755",
        EntryKind::Link => "120000",
        EntryKind::Commit => "160000",
        _ => "100644",
    }
}

/// git's octal mode string for an index entry.
pub(crate) fn index_mode_str(mode: gix::index::entry::Mode) -> &'static str {
    use gix::index::entry::Mode;
    // COMMIT (0o160000) shares SYMLINK's bits, so test it first.
    if mode.is_submodule() {
        "160000"
    } else if mode.contains(Mode::SYMLINK) {
        "120000"
    } else if mode.contains(Mode::FILE_EXECUTABLE) {
        "100755"
    } else {
        "100644"
    }
}

/// git's binary heuristic: a NUL byte in the first 8000 bytes. Running the line
/// differ over binary content would dump raw bytes into the diff (garbling the
/// magit buffer and breaking its file/hunk parsing), so we detect it first.
pub(crate) fn diff_is_binary(data: &[u8]) -> bool {
    data.iter().take(8000).any(|&b| b == 0)
}

/// `diff --git`-format text for one changed file. `old`/`new` are `None` for an
/// addition/deletion respectively; the `&str` is that side's git mode.
pub(crate) fn diff_one_file(
    path: &str,
    old: Option<(&[u8], &str)>,
    new: Option<(&[u8], &str)>,
) -> String {
    let empty: &[u8] = &[];
    let oc = old.map_or(empty, |(c, _)| c);
    let nc = new.map_or(empty, |(c, _)| c);
    // A mode change (e.g. `chmod +x`) gets git's `old mode`/`new mode` header,
    // and is a change on its own even when the content is identical.
    let mode_header = match (old, new) {
        (Some((_, om)), Some((_, nm))) if om != nm => format!("old mode {om}\nnew mode {nm}\n"),
        _ => String::new(),
    };

    // Binary files: emit `Binary files … differ` with no body, exactly like git —
    // no content, so nothing to garble or to fail to parse.
    if oc != nc && (diff_is_binary(oc) || diff_is_binary(nc)) {
        let mut out = format!("diff --git a/{path} b/{path}\n{mode_header}");
        match (old, new) {
            (None, Some((_, mode))) => out.push_str(&format!(
                "new file mode {mode}\nBinary files /dev/null and b/{path} differ\n"
            )),
            (Some((_, mode)), None) => out.push_str(&format!(
                "deleted file mode {mode}\nBinary files a/{path} and /dev/null differ\n"
            )),
            _ => out.push_str(&format!("Binary files a/{path} and b/{path} differ\n")),
        }
        return out;
    }

    let Some(hunks) = diff_hunks(oc, nc) else {
        if !mode_header.is_empty() {
            // Mode-only change: just the header, no hunks (as git prints it).
            return format!("diff --git a/{path} b/{path}\n{mode_header}");
        }
        return String::new(); // identical → nothing (callers pre-filter, but be safe)
    };
    let mut out = format!("diff --git a/{path} b/{path}\n{mode_header}");
    match (old, new) {
        (None, Some((_, mode))) => {
            out.push_str(&format!(
                "new file mode {mode}\n--- /dev/null\n+++ b/{path}\n"
            ));
        }
        (Some((_, mode)), None) => {
            out.push_str(&format!(
                "deleted file mode {mode}\n--- a/{path}\n+++ /dev/null\n"
            ));
        }
        _ => out.push_str(&format!("--- a/{path}\n+++ b/{path}\n")),
    }
    out.push_str(&hunks);
    out
}

/// A path's blob id + git mode on one side of a diff (a tree or the index).
pub(crate) type GixSide = (gix::ObjectId, &'static str);

/// Git mode of a submodule (gitlink) entry. Its id names a commit in the
/// *submodule's* repo, so it must never be looked up as a blob here.
pub(crate) const GITLINK_MODE: &str = "160000";

/// The bytes git diffs for a gitlink: `Subproject commit <hex>` — exactly what
/// `git diff` shows for a moved submodule, so magit parses it as a normal hunk.
pub(crate) fn gitlink_text(id: &gix::oid) -> Vec<u8> {
    format!("Subproject commit {}\n", id.to_hex()).into_bytes()
}

/// Content of one side of a diff: the blob for files/symlinks, the synthetic
/// `Subproject commit` line for gitlinks.
fn side_content(
    repo: &gix::Repository,
    id: gix::ObjectId,
    mode: &str,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    if mode == GITLINK_MODE {
        Ok(gitlink_text(&id))
    } else {
        Ok(repo.find_object(id)?.data.clone())
    }
}

/// Flatten a tree to `path → (id, mode)` for every file it contains.
/// `.files()` records directories (trees) too; we keep only blobs/symlinks and
/// submodules (commits), else a "deleted directory" would diff the raw tree
/// object — bytes that garble the buffer and break magit's parser. Submodule
/// ids are rendered via [`gitlink_text`], never read as objects.
pub(crate) fn tree_side_map(
    tree: &gix::Tree<'_>,
) -> Result<std::collections::BTreeMap<Vec<u8>, GixSide>, Box<dyn std::error::Error>> {
    Ok(tree
        .traverse()
        .breadthfirst
        .files()?
        .into_iter()
        .filter(|e| e.mode.is_blob_or_symlink() || e.mode.is_commit())
        .map(|e| (Vec::from(e.filepath), (e.oid, tree_mode_str(e.mode))))
        .collect())
}

/// `git diff`-format text between two `path → (id, mode)` sides (tree↔tree or
/// tree↔index). Shared by `gix-diff-cached` and `gix-show`.
pub(crate) fn diff_side_maps(
    repo: &gix::Repository,
    old: &std::collections::BTreeMap<Vec<u8>, GixSide>,
    new: &std::collections::BTreeMap<Vec<u8>, GixSide>,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut keys: Vec<&Vec<u8>> = old.keys().chain(new.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = String::new();
    // Content of an optional side; `Err(())` = unreadable object.
    let content = |side: Option<&GixSide>| -> Result<Option<(Vec<u8>, &'static str)>, ()> {
        match side {
            Some((id, m)) => side_content(repo, *id, m)
                .map(|c| Some((c, *m)))
                .map_err(|_| ()),
            None => Ok(None),
        }
    };
    for k in keys {
        let (o, n) = match (old.get(k), new.get(k)) {
            (Some(o), Some(n)) if o != n => (Some(o), Some(n)),
            (None, Some(n)) => (None, Some(n)),
            (Some(o), None) => (Some(o), None),
            _ => continue,
        };
        // One unreadable object skips that path rather than blanking the diff.
        let (Ok(o), Ok(n)) = (content(o), content(n)) else {
            continue;
        };
        let path = String::from_utf8_lossy(k);
        out.push_str(&diff_one_file(
            &path,
            o.as_ref().map(|(c, m)| (c.as_slice(), *m)),
            n.as_ref().map(|(c, m)| (c.as_slice(), *m)),
        ));
    }
    Ok(out)
}

/// `(gix-diff dir)` / `(gix-diff-cached dir)` backend. `cached` = false diffs the
/// index against the working tree (`git diff`); `cached` = true diffs HEAD
/// against the index (`git diff --cached`). Untracked files are excluded, as git
/// does. Errors (bare repo, etc.) surface as "" → an empty section in magit.
pub(crate) fn gix_diff_text(dir: &str, cached: bool) -> Result<String, Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;
    let repo = gix::discover(dir)?;
    let index = repo.open_index()?;
    let mut out = String::new();

    if cached {
        // HEAD tree vs index. No HEAD yet (unborn) → empty tree, so every staged
        // path reads as an addition (initial commit). Gitlinks are kept on both
        // sides (rendered as `Subproject commit` lines), so a staged submodule
        // bump shows up and an untouched one compares equal by id.
        let head = match repo.head_tree() {
            Ok(t) => tree_side_map(&t)?,
            Err(_) => BTreeMap::new(),
        };
        let mut head = head;
        let mut idx: BTreeMap<Vec<u8>, GixSide> = BTreeMap::new();
        for e in index.entries() {
            if e.stage() != gix::index::entry::Stage::Unconflicted {
                // An unmerged path has nothing staged (git shows it only as
                // unmerged); without this its absent stage-0 entry would read
                // as a staged deletion of the HEAD version.
                head.remove(e.path(&index));
                continue;
            }
            if e.mode.is_sparse() {
                continue;
            }
            idx.insert(e.path(&index).to_vec(), (e.id, index_mode_str(e.mode)));
        }
        out.push_str(&diff_side_maps(&repo, &head, &idx)?);
    } else {
        // index vs working tree.
        let workdir = repo.workdir().ok_or("bare repository")?.to_path_buf();
        let index_time = index.timestamp();
        for e in index.entries() {
            if e.stage() != gix::index::entry::Stage::Unconflicted
                || e.mode.is_sparse()
                || e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)
            {
                continue;
            }
            let path = String::from_utf8_lossy(e.path(&index)).into_owned();
            let mode = index_mode_str(e.mode);
            // A single unreadable entry is skipped, never fatal to the diff.
            match worktree_change(
                &repo,
                &workdir,
                e,
                &path,
                e.stat.is_racy(index_time, Default::default()),
            ) {
                Some(WorktreeChange::Deleted) => {
                    if let Ok(o) = side_content(&repo, e.id, mode) {
                        out.push_str(&diff_one_file(&path, Some((&o, mode)), None));
                    }
                }
                Some(WorktreeChange::Modified { old, new, new_mode }) => {
                    out.push_str(&diff_one_file(
                        &path,
                        Some((&old, mode)),
                        Some((&new, new_mode)),
                    ));
                }
                None => {}
            }
        }
    }
    Ok(out)
}

/// How a tracked path's working-tree copy differs from its index entry.
pub(crate) enum WorktreeChange {
    Deleted,
    /// Old (index) and new (worktree) content — blob bytes, a symlink's target,
    /// or a gitlink's `Subproject commit` line.
    Modified {
        old: Vec<u8>,
        new: Vec<u8>,
        /// The worktree file's git mode — differs from the index entry's on a
        /// `chmod ±x`, which is a change even when the bytes are identical.
        new_mode: &'static str,
    },
}

/// Compare one index entry with its working-tree file; `None` when unchanged
/// or unreadable (one bad file must never abort a whole diff/status). Clean
/// files are skipped from the index's stat cache (size/mtime/ino…) without
/// reading them, unless the entry is racy (modified in the same second the
/// index was written), in which case content decides — git's own strategy.
/// Submodules compare their checked-out HEAD; symlinks their target path.
pub(crate) fn worktree_change(
    repo: &gix::Repository,
    workdir: &std::path::Path,
    e: &gix::index::Entry,
    path: &str,
    racy: bool,
) -> Option<WorktreeChange> {
    let stat_opts = gix::index::entry::stat::Options::default();
    let file = workdir.join(path);
    let meta = match gix::index::fs::Metadata::from_path_no_follow(&file) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Some(WorktreeChange::Deleted);
        }
        Err(_) => return None,
    };

    if e.mode.is_submodule() {
        // Uninitialized (empty dir) or unreadable submodules show no change.
        let head = gix::open(&file).ok()?.head_id().ok()?.detach();
        return (head != e.id).then(|| WorktreeChange::Modified {
            old: gitlink_text(&e.id),
            new: gitlink_text(&head),
            new_mode: GITLINK_MODE,
        });
    }

    let is_link = e.mode.contains(gix::index::entry::Mode::SYMLINK);
    let old_mode = index_mode_str(e.mode);
    // The executable bit, as git tracks it: only for regular files, and only
    // when `core.fileMode` is on (it's off on filesystems without exec bits).
    let new_mode = if is_link
        || !meta.is_file()
        || !repo
            .filesystem_options()
            .map(|c| c.executable_bit)
            .unwrap_or(true)
    {
        old_mode
    } else if meta.is_executable() {
        "100755"
    } else {
        "100644"
    };
    let mode_changed = new_mode != old_mode;

    if !racy
        && !mode_changed
        && let Ok(disk_stat) = gix::index::entry::Stat::from_fs(&meta)
        && e.stat.matches(&disk_stat, stat_opts)
    {
        return None;
    }

    // Symlinks diff their target path (what git stores), not the pointee.
    let new = if is_link {
        link_target_bytes(&std::fs::read_link(&file).ok()?)
    } else {
        std::fs::read(&file).ok()?
    };
    let old = repo.find_object(e.id).ok()?.data.clone();
    (mode_changed || new != old).then_some(WorktreeChange::Modified { old, new, new_mode })
}

/// A symlink target as the raw bytes git stores in the link's blob.
fn link_target_bytes(target: &std::path::Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        target.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        target.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

/// `(gix-show dir rev)` backend: `git show <rev>`-format text — the commit
/// header (`commit`/`Merge`/`Author`/`Date`, message indented 4 spaces) followed
/// by the diff against its first parent (or the empty tree for a root commit).
/// Display-only; magit colorizes it by line prefix.
pub(crate) fn gix_show(dir: &str, rev: &str) -> Result<String, Box<dyn std::error::Error>> {
    use gix::bstr::BStr;
    use std::collections::BTreeMap;
    let repo = gix::discover(dir)?;
    let id = repo.rev_parse_single(BStr::new(rev))?.detach();
    let commit = repo.find_commit(id)?;
    let parents: Vec<gix::ObjectId> = commit.parent_ids().map(|p| p.detach()).collect();

    let mut out = format!("commit {}\n", id.to_hex());
    if parents.len() > 1 {
        let shorts: Vec<String> = parents
            .iter()
            .map(|p| p.to_hex_with_len(7).to_string())
            .collect();
        out.push_str(&format!("Merge: {}\n", shorts.join(" ")));
    }
    let author = commit.author()?;
    out.push_str(&format!("Author: {} <{}>\n", author.name, author.email));
    let t = author.time()?;
    // git's default date: the day unpadded ("Nov 6", not "Nov  6").
    let date = git_date(t, "%a %b %-d %H:%M:%S %Y %z");
    out.push_str(&format!("Date:   {date}\n\n"));
    for line in commit.message_raw()?.to_string().lines() {
        out.push_str("    ");
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');

    // Diff against the first parent (empty tree for a root commit).
    let new_map = tree_side_map(&commit.tree()?)?;
    let old_map = match parents.first() {
        Some(p) => tree_side_map(&repo.find_commit(*p)?.tree()?)?,
        None => BTreeMap::new(),
    };
    out.push_str(&diff_side_maps(&repo, &old_map, &new_map)?);
    Ok(out)
}
