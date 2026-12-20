//! Git blame backends (`gix-blame` / `gix-blame-text`).

use std::collections::HashMap;

use super::diff::diff_lines;
use super::{git_date, repo_rel_path};

/// Shared core of [`gix_blame`] / [`gix_blame_text`]: blame `file` (absolute,
/// or relative to `dir`) at HEAD, returning the repo, the file's bytes, and the
/// blame entries sorted by line. `None` when the alignment guard trips (file
/// untracked at HEAD or differing from it) — the caller's cue to fall back to
/// `git blame`.
#[allow(clippy::type_complexity)]
fn blame_head(
    dir: &str,
    file: &str,
) -> Result<
    Option<(gix::Repository, Vec<u8>, Vec<gix::blame::BlameEntry>)>,
    Box<dyn std::error::Error>,
> {
    use gix::bstr::BStr;
    let repo = gix::discover(dir)?;
    // Resolve `file` (absolute, or relative to `dir`) to a repo-root-relative
    // path, the way `git blame -C dir -- file` does — callers (e.g. magit) pass
    // the buffer's path, not a path already relative to the repo root.
    let abs = {
        let p = std::path::Path::new(file);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::path::Path::new(dir).join(p)
        }
    };
    let rel = repo_rel_path(&repo, &abs)
        .unwrap_or_else(|| std::fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone()));

    // Bail to git unless the working-tree file matches HEAD's blob byte-for-byte.
    let Some(entry) = repo.head_tree()?.lookup_entry_by_path(&rel)? else {
        return Ok(None); // not tracked at HEAD → let git handle it
    };
    let data = std::fs::read(&abs)?;
    if entry.object()?.data != data {
        return Ok(None); // working tree differs from HEAD → fall back to git
    }
    drop(entry);

    let rel = rel.to_string_lossy();
    let head = repo.head_id()?.detach();
    let opts = gix::repository::blame_file::Options::default();
    let outcome = repo.blame_file(BStr::new(rel.as_bytes()), head, opts)?;
    let mut entries = outcome.entries;
    entries.sort_by_key(|e| e.start_in_blamed_file);
    Ok(Some((repo, data, entries)))
}

/// `(gix-blame dir file)` backend: one row per line of `file` (absolute or
/// relative to `dir`) as committed at HEAD, in file order:
/// `"<1-based-line>\t<sha>\t<author>\t<author-epoch>\t<summary>"` (full 40-hex
/// SHA, author time as Unix seconds — the fields magit's blame UI needs).
///
/// Alignment guard: gix blames HEAD's committed blob, but the buffer shows the
/// *working-tree* file. The two only line up row-for-row when they're
/// byte-identical, so when the on-disk file differs from HEAD (uncommitted
/// edits) — or isn't tracked at HEAD — we return an empty list. magit treats
/// that as "gix can't" and falls back to `git blame`, which blames the working
/// tree (and marks uncommitted lines). This is the "gix where possible, git
/// otherwise" boundary.
pub(crate) fn gix_blame(dir: &str, file: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let Some((repo, _data, entries)) = blame_head(dir, file)? else {
        return Ok(Vec::new());
    };

    // Resolve each commit's "sha\tauthor\tepoch\tsummary" once — adjacent blame
    // hunks often share one.
    let mut cache: HashMap<gix::ObjectId, String> = HashMap::new();
    let mailmap = repo.open_mailmap(); // git blame maps authors through .mailmap
    let mut rows = Vec::new();
    for entry in entries {
        let meta = match cache.get(&entry.commit_id) {
            Some(m) => m.clone(),
            None => {
                let commit = repo.find_commit(entry.commit_id)?;
                let author = commit.author()?;
                let m = format!(
                    "{}\t{}\t{}\t{}",
                    entry.commit_id.to_hex(),
                    mailmap.resolve(author).name,
                    author.seconds(),
                    commit.message()?.summary()
                );
                cache.insert(entry.commit_id, m.clone());
                m
            }
        };
        for i in 0..entry.len.get() {
            // `start_in_blamed_file` is 0-based; editor lines are 1-based.
            rows.push(format!("{}\t{}", entry.start_in_blamed_file + i + 1, meta));
        }
    }
    Ok(rows)
}

/// `(gix-blame-text dir file)` backend: `git blame --date=short`-format text
/// for `file` at HEAD — `<hash> (<author> <YYYY-MM-DD> <line>) <content>`,
/// author padded to the widest name and the line number right-aligned like
/// git. Root commits get git's `^` boundary marker. Empty when the alignment
/// guard trips (see [`blame_head`]); the caller falls back to `git blame`.
pub(crate) fn gix_blame_text(dir: &str, file: &str) -> Result<String, Box<dyn std::error::Error>> {
    let Some((repo, data, entries)) = blame_head(dir, file)? else {
        return Ok(String::new());
    };
    // Per commit: (is root, author, date in the author's own UTC offset — what
    // `--date=short` prints).
    let mut meta: HashMap<gix::ObjectId, (bool, String, String)> = HashMap::new();
    // git's hash column: the longest unique abbreviation among the blamed
    // commits (honouring `core.abbrev` / auto-scaling), plus one so a root
    // commit's `^` boundary marker fits in the same width.
    let mut abbrev = 0;
    let mailmap = repo.open_mailmap(); // git blame maps authors through .mailmap
    for entry in &entries {
        if meta.contains_key(&entry.commit_id) {
            continue;
        }
        let commit = repo.find_commit(entry.commit_id)?;
        let author = commit.author()?;
        let time = author.time()?;
        let date = git_date(time, "%Y-%m-%d");
        let is_root = commit.parent_ids().next().is_none();
        abbrev = abbrev.max(commit.id().shorten_or_id().hex_len() + 1);
        let name = mailmap.resolve(author).name.to_string();
        meta.insert(entry.commit_id, (is_root, name, date));
    }
    let abbrev = abbrev.min(
        entries
            .first()
            .map_or(40, |e| e.commit_id.kind().len_in_hex()),
    );
    let lines = diff_lines(&data);
    let author_w = meta
        .values()
        .map(|m| m.1.chars().count())
        .max()
        .unwrap_or(0);
    let line_w = lines.len().to_string().len();
    let mut out = String::new();
    for entry in &entries {
        let (is_root, author, date) = &meta[&entry.commit_id];
        let hash = if *is_root {
            format!("^{}", entry.commit_id.to_hex_with_len(abbrev - 1))
        } else {
            entry.commit_id.to_hex_with_len(abbrev).to_string()
        };
        for i in 0..entry.len.get() {
            let n = (entry.start_in_blamed_file + i) as usize;
            let content = lines.get(n).copied().unwrap_or_default();
            let content = String::from_utf8_lossy(content.strip_suffix(b"\n").unwrap_or(content));
            out.push_str(&format!(
                "{hash} ({author:<author_w$} {date} {:>line_w$}) {content}\n",
                n + 1
            ));
        }
    }
    Ok(out)
}
