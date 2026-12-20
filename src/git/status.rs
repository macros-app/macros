//! Porcelain v1 `gix-status` and branch/ahead-behind backends.

use super::diff::{GixSide, WorktreeChange, index_mode_str, tree_side_map, worktree_change};

// --- gix status (porcelain v1 without a subprocess) --------------------------
// Backs `gix-status`, the last hot-path read magit had on `git`. Produces
// `git status --porcelain --branch --untracked-files=all`-format lines so
// magit's `magit-porcelain-full` parser is unchanged. Renames are NOT detected
// (a rename reads as a delete + add, i.e. matches `git status --no-renames`).

/// Count commits reachable from `tip` but not `base` — git's ahead/behind number.
pub(crate) fn gix_count_excl(
    repo: &gix::Repository,
    tip: gix::ObjectId,
    base: gix::ObjectId,
) -> usize {
    repo.rev_walk(Some(tip))
        .with_hidden(Some(base))
        .all()
        .map(|w| w.filter_map(Result::ok).count())
        .unwrap_or(0)
}

/// The short name of the checked-out branch for the repo enclosing `dir`, e.g.
/// "main". Empty when `dir` isn't in a git work tree or HEAD is detached (no
/// branch). The native form of `git rev-parse --abbrev-ref HEAD`.
pub(crate) fn gix_branch(dir: &str) -> String {
    gix::discover(dir)
        .ok()
        .and_then(|repo| repo.head_name().ok().flatten())
        .map(|n| n.shorten().to_string())
        .unwrap_or_default()
}

/// The `## …` porcelain branch header: `## branch...upstream [ahead N, behind M]`,
/// or the `No commits yet` / `HEAD (no branch)` forms magit-parse-branch-line knows.
pub(crate) fn gix_status_branch_line(repo: &gix::Repository) -> String {
    use gix::bstr::BStr;
    let Some(head_name) = repo.head_name().ok().flatten() else {
        return "## HEAD (no branch)".to_string();
    };
    let branch = head_name.shorten().to_string();
    let head_id = match repo.head_id() {
        Ok(id) => id.detach(),
        Err(_) => return format!("## No commits yet on {branch}"),
    };
    let upstream = repo.head_ref().ok().flatten().and_then(|r| {
        r.remote_tracking_ref_name(gix::remote::Direction::Fetch)
            .and_then(|x| x.ok())
            .map(|n| n.shorten().to_string())
    });
    let Some(up) = upstream else {
        return format!("## {branch}");
    };
    let Some(up_id) = repo
        .rev_parse_single(BStr::new(up.as_bytes()))
        .ok()
        .map(|id| id.detach())
    else {
        return format!("## {branch}...{up} [gone]");
    };
    let (ahead, behind) = (
        gix_count_excl(repo, head_id, up_id),
        gix_count_excl(repo, up_id, head_id),
    );
    if ahead == 0 && behind == 0 {
        return format!("## {branch}...{up}");
    }
    let mut ab = Vec::new();
    if ahead > 0 {
        ab.push(format!("ahead {ahead}"));
    }
    if behind > 0 {
        ab.push(format!("behind {behind}"));
    }
    format!("## {branch}...{up} [{}]", ab.join(", "))
}

/// One porcelain status row: a `path` with its staged (`x`) and unstaged (`y`)
/// codes. `x`/`y` are `' '` (unchanged), `M`/`A`/`D`, or `?` (untracked).
pub(crate) struct StatusEntry {
    pub(super) path: String,
    pub(super) x: char,
    pub(super) y: char,
}

/// `XY`-classified change rows for `gix-status`: tracked changes sorted by
/// path, then untracked (`??`) ones, as git orders them. X = index-vs-HEAD
/// (staged), Y = worktree-vs-index (unstaged); unmerged paths carry git's
/// two-letter conflict code (`UU`, `AA`, `DU`, …).
pub(crate) fn gix_status_entries(
    repo: &gix::Repository,
) -> Result<Vec<StatusEntry>, Box<dyn std::error::Error>> {
    use std::collections::{BTreeMap, HashSet};
    let index = repo.open_index()?;
    let workdir = repo.workdir().ok_or("bare repository")?.to_path_buf();

    // index (stage 0) path→(oid, mode), plus every index path (any stage) for
    // the untracked test, plus the stages present for each unmerged path.
    let mut idx: BTreeMap<Vec<u8>, GixSide> = BTreeMap::new();
    let mut idx_paths: HashSet<Vec<u8>> = HashSet::new();
    let mut conflicts: BTreeMap<Vec<u8>, u8> = BTreeMap::new();
    // Submodule checkouts: their files belong to another repo, never untracked.
    let mut gitlink_dirs: HashSet<std::path::PathBuf> = HashSet::new();
    for e in index.entries() {
        idx_paths.insert(e.path(&index).to_vec());
        if e.mode.is_submodule() {
            gitlink_dirs.insert(workdir.join(String::from_utf8_lossy(e.path(&index)).as_ref()));
        }
        match e.stage() {
            gix::index::entry::Stage::Unconflicted => {
                idx.insert(e.path(&index).to_vec(), (e.id, index_mode_str(e.mode)));
            }
            stage => *conflicts.entry(e.path(&index).to_vec()).or_default() |= 1 << stage as u8,
        }
    }
    let head = match repo.head_tree() {
        Ok(t) => tree_side_map(&t)?,
        Err(_) => BTreeMap::new(),
    };

    let mut codes: BTreeMap<Vec<u8>, [char; 2]> = BTreeMap::new();

    // Unmerged paths get git's two-letter conflict code instead of X/Y.
    for (k, stages) in &conflicts {
        codes.insert(k.clone(), unmerged_code(*stages));
    }

    // X — staged (HEAD tree vs index). Mode counts too (`chmod +x` + add).
    let mut staged: Vec<&Vec<u8>> = head.keys().chain(idx.keys()).collect();
    staged.sort();
    staged.dedup();
    for k in staged {
        if conflicts.contains_key(k) {
            continue;
        }
        let x = match (head.get(k), idx.get(k)) {
            (None, Some(_)) => 'A',
            (Some(_), None) => 'D',
            (Some(h), Some(i)) if h != i => 'M',
            _ => continue,
        };
        codes.entry(k.clone()).or_insert([' ', ' '])[0] = x;
    }

    // Y — unstaged (index vs working tree). Skip reading content when the
    // index's stat cache says the file is clean, the way git does.
    let index_time = index.timestamp();
    for e in index.entries() {
        if e.stage() != gix::index::entry::Stage::Unconflicted
            || e.mode.is_sparse()
            || e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)
        {
            continue;
        }
        let rel = e.path(&index).to_vec();
        let path = String::from_utf8_lossy(&rel).into_owned();
        let y = match worktree_change(
            repo,
            &workdir,
            e,
            &path,
            e.stat.is_racy(index_time, Default::default()),
        ) {
            Some(WorktreeChange::Deleted) => 'D',
            Some(WorktreeChange::Modified { .. }) => 'M',
            None => continue,
        };
        codes.entry(rel).or_insert([' ', ' '])[1] = y;
    }

    // Untracked — gitignore-aware worktree walk; files absent from the index
    // (at any stage: `git rm --cached foo` leaves foo in HEAD but untracked).
    // Only git's ignore rules apply — not ripgrep's `.ignore` files. A nested
    // repository that isn't a submodule is one untracked `dir/` entry, as git
    // reports it, rather than every file inside it.
    let nested: std::sync::Arc<std::sync::Mutex<Vec<std::path::PathBuf>>> = Default::default();
    let nested_w = nested.clone();
    let walker = ignore::WalkBuilder::new(&workdir)
        .hidden(false) // dotfiles are tracked by git
        .ignore(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .filter_entry(move |d| {
            if d.depth() == 0 {
                return true;
            }
            if d.file_name() == ".git" || gitlink_dirs.contains(d.path()) {
                return false;
            }
            if d.file_type().is_some_and(|t| t.is_dir()) && d.path().join(".git").exists() {
                nested_w.lock().unwrap().push(d.path().to_path_buf());
                return false;
            }
            true
        })
        .build();
    // Kept apart from `codes`: a path can be both (`git rm --cached foo` is a
    // staged `D ` *and* an untracked `??`), and git lists untracked last.
    let mut untracked: std::collections::BTreeSet<Vec<u8>> = Default::default();
    let rel_of = |path: &std::path::Path| -> Option<Vec<u8>> {
        let rel = path.strip_prefix(&workdir).ok()?;
        Some(rel.to_string_lossy().replace('\\', "/").into_bytes())
    };
    for entry in walker.filter_map(Result::ok) {
        if !entry
            .file_type()
            .is_some_and(|t| t.is_file() || t.is_symlink())
        {
            continue;
        }
        let Some(rel) = rel_of(entry.path()) else {
            continue;
        };
        if !idx_paths.contains(&rel) {
            untracked.insert(rel);
        }
    }
    for dir in nested.lock().unwrap().iter() {
        if let Some(mut rel) = rel_of(dir) {
            rel.push(b'/');
            untracked.insert(rel);
        }
    }

    Ok(codes
        .into_iter()
        .chain(untracked.into_iter().map(|p| (p, ['?', '?'])))
        .map(|(p, [x, y])| StatusEntry {
            path: String::from_utf8_lossy(&p).into_owned(),
            x,
            y,
        })
        .collect())
}

/// git's porcelain code for an unmerged path, from the bitmask of index stages
/// present (bit 1 = base, 2 = ours, 3 = theirs).
pub(super) fn unmerged_code(stages: u8) -> [char; 2] {
    const BASE: u8 = 1 << 1;
    const OURS: u8 = 1 << 2;
    const THEIRS: u8 = 1 << 3;
    match stages & (BASE | OURS | THEIRS) {
        BASE => ['D', 'D'],
        OURS => ['A', 'U'],
        x if x == BASE | OURS => ['U', 'D'],
        THEIRS => ['U', 'A'],
        x if x == BASE | THEIRS => ['D', 'U'],
        x if x == OURS | THEIRS => ['A', 'A'],
        _ => ['U', 'U'],
    }
}

/// `(gix-status dir)` backend: porcelain v1 lines, header first.
pub(crate) fn gix_status(dir: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repo = gix::discover(dir)?;
    let mut out = vec![gix_status_branch_line(&repo)];
    for e in gix_status_entries(&repo)? {
        out.push(format!("{}{} {}", e.x, e.y, e.path));
    }
    Ok(out)
}
