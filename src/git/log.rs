//! Git log and ref decoration backends.

use std::collections::HashMap;

use super::git_date;

/// One commit's metadata row, shared by `gix-log` and `gix-blame`:
/// `"<shorthash>\t<author>\t<YYYY-MM-DD>\t<summary>"`. Tab-separated because
/// author names and commit summaries contain spaces and colons, so the
/// `path:line:text` colon convention `grep-files` uses wouldn't round-trip. The
/// date is in the author's own zone, as `git log --date=short` prints it.
pub(crate) fn gix_commit_row(
    repo: &gix::Repository,
    id: &gix::ObjectId,
) -> Result<String, Box<dyn std::error::Error>> {
    let commit = repo.find_commit(*id)?;
    let short = id.to_hex_with_len(8).to_string();
    let author = commit.author()?;
    let name = author.name.to_string();
    let date = git_date(author.time()?, "%Y-%m-%d");
    let summary = commit.message()?.summary().to_string();
    Ok(format!("{short}\t{name}\t{date}\t{summary}"))
}

/// One `git log --oneline`-style row: `"<short7>[ (<decorations>)] <summary>"`
/// — 7-char abbreviation matching git's default. Shared by the oneline /
/// decorated / range / file log backends; `decos` is the [`ref_decorations`]
/// map for the decorated variants (`None` = undecorated).
pub(crate) fn gix_oneline_row(
    repo: &gix::Repository,
    id: gix::ObjectId,
    decos: Option<&HashMap<gix::ObjectId, Vec<String>>>,
) -> Result<String, Box<dyn std::error::Error>> {
    let summary = repo.find_commit(id)?.message()?.summary().to_string();
    let deco = decos
        .and_then(|d| d.get(&id))
        .map(|v| format!(" ({})", v.join(", ")))
        .unwrap_or_default();
    Ok(format!("{}{} {}", id.to_hex_with_len(7), deco, summary))
}

/// `(gix-log dir n)` backend: up to `n` commits reachable from HEAD, newest
/// first, each a commit row. Errors (not a repo, unborn HEAD) surface to Scheme
/// as an empty list, the same way `walk-files` yields nothing for a missing dir.
pub(crate) fn gix_log(dir: &str, max: usize) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repo = gix::discover(dir)?;
    let head = repo.head_id()?;
    let mut rows = Vec::new();
    for info in repo.rev_walk(Some(head.detach())).all()?.take(max) {
        rows.push(gix_commit_row(&repo, &info?.id)?);
    }
    Ok(rows)
}

/// `(gix-log-oneline dir n)` backend: up to `n` commits from HEAD, newest first,
/// each `"<shorthash> <summary>"` — the native form of `git log --oneline -n N`.
/// 7-char abbreviation matches git's default; magit accents the first token as
/// the hash and uses it as a `git show` ref.
pub(crate) fn gix_log_oneline(
    dir: &str,
    max: usize,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repo = gix::discover(dir)?;
    let head = repo.head_id()?;
    let mut rows = Vec::new();
    for info in repo.rev_walk(Some(head.detach())).all()?.take(max) {
        rows.push(gix_oneline_row(&repo, info?.id, None)?);
    }
    Ok(rows)
}

/// `oid → ["HEAD -> main", "tag: v1", "origin/main"]` for `git log --decorate`.
/// Tags get a `tag:` prefix; the checked-out branch gets `HEAD ->`. Built from
/// the ref-name prefix so no Category import is needed.
pub(crate) fn ref_decorations(
    repo: &gix::Repository,
) -> std::collections::HashMap<gix::ObjectId, Vec<String>> {
    let mut map: std::collections::HashMap<gix::ObjectId, Vec<String>> =
        std::collections::HashMap::new();
    let head_branch = repo
        .head_name()
        .ok()
        .flatten()
        .map(|n| n.shorten().to_string());
    if let Ok(platform) = repo.references()
        && let Ok(iter) = platform.all()
    {
        for r in iter.filter_map(Result::ok) {
            let full = r.name().as_bstr().to_string();
            let short = r.name().shorten().to_string();
            let deco = if let Some(t) = full.strip_prefix("refs/tags/") {
                format!("tag: {t}")
            } else if full.starts_with("refs/heads/") {
                if head_branch.as_deref() == Some(short.as_str()) {
                    format!("HEAD -> {short}")
                } else {
                    short
                }
            } else if full.starts_with("refs/remotes/") {
                short
            } else {
                continue; // HEAD, stash, notes, …
            };
            let mut r = r;
            if let Ok(id) = r.peel_to_id() {
                map.entry(id.detach()).or_default().push(deco);
            }
        }
    }
    map
}

/// `(gix-log-decorated dir all? n)`: up to `n` commits newest-first, each
/// `"<short> [(<decorations>)] <summary>"` — `git log --oneline --decorate
/// [--all]`. magit keeps git for the `--graph` variant.
pub(crate) fn gix_log_decorated(
    dir: &str,
    all: bool,
    max: usize,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    use gix::revision::walk::Sorting;
    use gix::traverse::commit::simple::CommitTimeOrder;
    let repo = gix::discover(dir)?;
    let decos = ref_decorations(&repo);
    let tips: Vec<gix::ObjectId> = if all {
        repo.references()?
            .all()?
            .filter_map(Result::ok)
            .filter_map(|mut r| r.peel_to_id().ok().map(|id| id.detach()))
            // A tag can point at a tree or blob; such a tip would make the
            // whole rev-walk fail, so keep commits only.
            .filter(|id| {
                repo.find_header(*id)
                    .is_ok_and(|h| h.kind() == gix::object::Kind::Commit)
            })
            .collect()
    } else {
        vec![repo.head_id()?.detach()]
    };
    if tips.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for info in repo
        .rev_walk(tips)
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()?
        .take(max)
    {
        rows.push(gix_oneline_row(&repo, info?.id, Some(&decos))?);
    }
    Ok(rows)
}

/// `(gix-log-range dir tip hidden n)`: up to `n` commits reachable from `tip`
/// but not `hidden`, newest-first, as `"<short> <summary>"` — `git log
/// --oneline hidden..tip`, used for the unpushed/unpulled sections.
pub(crate) fn gix_log_range(
    dir: &str,
    tip: &str,
    hidden: &str,
    max: usize,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    use gix::bstr::BStr;
    use gix::revision::walk::Sorting;
    use gix::traverse::commit::simple::CommitTimeOrder;
    let repo = gix::discover(dir)?;
    let tip_id = repo.rev_parse_single(BStr::new(tip))?.detach();
    let hidden_id = repo.rev_parse_single(BStr::new(hidden))?.detach();
    let mut rows = Vec::new();
    for info in repo
        .rev_walk(Some(tip_id))
        .with_hidden(Some(hidden_id))
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()?
        .take(max)
    {
        rows.push(gix_oneline_row(&repo, info?.id, None)?);
    }
    Ok(rows)
}

/// `(gix-log-file dir file n)`: up to `n` commits that changed `file` (path
/// relative to the repo root), newest-first, decorated — `git log --oneline
/// --decorate -n N -- <file>`. A commit "changed" the file when its blob differs
/// from the first parent's (including add/remove).
pub(crate) fn gix_log_file(
    dir: &str,
    file: &str,
    max: usize,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    use gix::revision::walk::Sorting;
    use gix::traverse::commit::simple::CommitTimeOrder;
    let repo = gix::discover(dir)?;
    let decos = ref_decorations(&repo);
    let path = std::path::Path::new(file);
    let blob_at = |commit: &gix::Commit<'_>| -> Option<gix::ObjectId> {
        commit
            .tree()
            .ok()?
            .lookup_entry_by_path(path)
            .ok()?
            .map(|e| e.id().detach())
    };
    let head = repo.head_id()?.detach();
    let mut rows = Vec::new();
    for info in repo
        .rev_walk(Some(head))
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()?
    {
        if rows.len() >= max {
            break;
        }
        let id = info?.id;
        let commit = repo.find_commit(id)?;
        let here = blob_at(&commit);
        let parent = match commit.parent_ids().next() {
            Some(p) => blob_at(&repo.find_commit(p.detach())?),
            None => None,
        };
        if here != parent {
            rows.push(gix_oneline_row(&repo, id, Some(&decos))?);
        }
    }
    Ok(rows)
}
