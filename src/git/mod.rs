//! Pure git backends (powered by `gix`) with no Steel coupling:
//!   * [`blame`] — commit blame at HEAD (`gix-blame`, `gix-blame-text`).
//!   * [`diff`] — unified diff generation and `gix-show`.
//!   * [`gutter`] — live working-tree-vs-HEAD diff marks for the editor gutter.
//!   * [`log`] — commit log, decorated log, range log, file history.
//!   * [`status`] — porcelain v1 status and branch header.

mod blame;
mod diff;
mod gutter;
mod log;
mod status;

pub(crate) use blame::{gix_blame, gix_blame_text};
pub(crate) use diff::{gix_diff_text, gix_show};
#[cfg(test)]
pub(crate) use gutter::diff_line_marks;
pub(crate) use gutter::git_diff_marks;
pub(crate) use log::{gix_log, gix_log_decorated, gix_log_file, gix_log_oneline, gix_log_range};
pub(crate) use status::{gix_branch, gix_status};

#[cfg(test)]
use diff::index_mode_str;
#[cfg(test)]
use status::gix_status_entries;

/// Resolve `path` to a path relative to `repo`'s working directory.
pub(super) fn repo_rel_path(
    repo: &gix::Repository,
    path: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let wd = repo
        .workdir()
        .and_then(|wd| std::fs::canonicalize(wd).ok())?;
    abs.strip_prefix(&wd).ok().map(std::path::Path::to_path_buf)
}

/// A git timestamp formatted (strftime-style) in its own UTC offset, as git
/// prints author dates; "" for a time or offset out of range.
fn git_date(time: gix::date::Time, fmt: &str) -> String {
    let (Ok(ts), Ok(off)) = (
        jiff::Timestamp::from_second(time.seconds),
        jiff::tz::Offset::from_seconds(time.offset),
    ) else {
        return String::new();
    };
    let zoned = ts.to_zoned_datetime(jiff::tz::TimeZone::fixed(off));
    jiff::fmt::strtime::format(fmt, &zoned).unwrap_or_default()
}

/// `(gix-git-dir dir)` backend: the absolute git dir of the repo enclosing
/// `dir` (`.git`, or `.git/worktrees/<name>` in a linked worktree), or "" when
/// `dir` isn't in a repo. The native form of `git rev-parse --absolute-git-dir`.
pub(crate) fn gix_git_dir(dir: &str) -> String {
    gix::discover(dir)
        .ok()
        .and_then(|repo| std::path::absolute(repo.git_dir()).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Which ref category [`gix_ref_names`] lists — the `git branch` /
/// `git branch -r` / `git tag` split.
#[derive(Clone, Copy)]
pub(crate) enum RefKind {
    Local,
    Remote,
    Tag,
}

/// Sorted short ref names for one category — backs `gix-branches` (local
/// branches), `gix-remote-branches` (`origin/main`…), and `gix-tags`. `kind`
/// picks the iterator the way `git branch` / `git branch -r` / `git tag` do.
pub(crate) fn gix_ref_names(
    dir: &str,
    kind: RefKind,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repo = gix::discover(dir)?;
    let platform = repo.references()?;
    let iter = match kind {
        RefKind::Local => platform.local_branches()?,
        RefKind::Remote => platform.remote_branches()?,
        RefKind::Tag => platform.tags()?,
    };
    let mut names: Vec<String> = iter
        .filter_map(|r| r.ok())
        .map(|r| r.name().shorten().to_string())
        .collect();
    names.sort();
    Ok(names)
}

/// `(gix-remotes dir)` backend: configured remote names (`origin`…), sorted.
pub(crate) fn gix_remotes(dir: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repo = gix::discover(dir)?;
    Ok(repo.remote_names().iter().map(|n| n.to_string()).collect())
}

/// `(gix-state dir)` backend: `"merge"` while a merge is in progress (MERGE_HEAD
/// present), `"rebase"` during a rebase (the rebase-merge/rebase-apply state
/// dirs), else `""`. Replaces magit's `rev-parse --verify MERGE_HEAD/REBASE_HEAD`
/// probes — git records this state on disk in the git dir, so we read it there.
pub(crate) fn gix_state(dir: &str) -> String {
    let Ok(repo) = gix::discover(dir) else {
        return String::new();
    };
    let git_dir = repo.git_dir();
    if git_dir.join("MERGE_HEAD").exists() {
        "merge".into()
    } else if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        "rebase".into()
    } else {
        String::new()
    }
}

/// `(gix-head-message dir full?)` backend: the HEAD commit's summary (`full` =
/// false → `git log -1 --format=%s`) or full message (`full` = true → `%B`).
/// Empty string when there are no commits yet.
pub(crate) fn gix_head_message(dir: &str, full: bool) -> String {
    let inner = || -> Result<String, Box<dyn std::error::Error>> {
        let repo = gix::discover(dir)?;
        let id = repo.head_id()?.detach();
        let commit = repo.find_commit(id)?;
        if full {
            Ok(commit.message_raw()?.to_string())
        } else {
            Ok(commit.message()?.summary().to_string())
        }
    };
    inner().unwrap_or_default()
}

/// `(gix-stash-list dir)`: `git stash list`-format lines, newest first
/// (`"stash@{0}: WIP on main: …"`). Stashes are entries in the `refs/stash`
/// reflog, whose message is exactly what git prints after the `stash@{N}:` tag.
pub(crate) fn gix_stash_list(dir: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repo = gix::discover(dir)?;
    let reference = match repo.find_reference("refs/stash") {
        Ok(r) => r,
        Err(_) => return Ok(Vec::new()), // no stashes
    };
    let mut platform = reference.log_iter();
    let mut msgs: Vec<String> = Vec::new();
    if let Some(iter) = platform.all()? {
        for line in iter {
            msgs.push(line?.message.to_string());
        }
    }
    // The reflog is oldest-first; `git stash list` is newest-first (stash@{0} =
    // most recent).
    Ok(msgs
        .into_iter()
        .rev()
        .enumerate()
        .map(|(i, msg)| format!("stash@{{{i}}}: {msg}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn git_dates_use_the_authors_offset() {
        // 2026-11-26 03:04:05 UTC, authored at -08:00: still the 25th there.
        let t = gix::date::Time::new(1_795_662_245, -8 * 3600);
        assert_eq!(git_date(t, "%Y-%m-%d"), "2026-11-25");
        assert_eq!(
            git_date(t, "%a %b %-d %H:%M:%S %Y %z"),
            "Wed Nov 25 19:04:05 2026 -0800"
        );
        let early = gix::date::Time::new(1_793_928_616, 0);
        assert_eq!(
            git_date(early, "%a %b %-d %H:%M:%S %Y %z"),
            "Fri Nov 6 01:30:16 2026 +0000"
        );
        // An offset no real zone has yields "" rather than a wrong date.
        assert_eq!(git_date(gix::date::Time::new(0, 100 * 3600), "%Y"), "");
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "protocol.file.allow=always"])
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// Submodules (gitlinks) and symlinks must diff like git, and one
    /// unreadable file must not blank the whole diff.
    #[cfg(unix)]
    #[test]
    fn diff_handles_submodules_symlinks_and_unreadable_files() {
        let root = std::env::temp_dir().join(format!("macros-gix-sub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (sub_src, top) = (root.join("sub-src"), root.join("top"));
        std::fs::create_dir_all(&sub_src).unwrap();
        std::fs::create_dir_all(&top).unwrap();

        git(&sub_src, &["init", "-q"]);
        std::fs::write(sub_src.join("s.txt"), "s\n").unwrap();
        git(&sub_src, &["add", "."]);
        git(&sub_src, &["commit", "-qm", "sub init"]);

        git(&top, &["init", "-q"]);
        std::fs::write(top.join("a.txt"), "a\n").unwrap();
        std::fs::write(top.join("locked.txt"), "x\n").unwrap();
        std::os::unix::fs::symlink("a.txt", top.join("link")).unwrap();
        git(&top, &["add", "."]);
        git(
            &top,
            &["submodule", "add", "-q", sub_src.to_str().unwrap(), "sub"],
        );
        git(&top, &["commit", "-qm", "init"]);
        let d = top.to_str().unwrap();

        // Clean tree: nothing unstaged, nothing staged, no submodule files
        // reported as untracked.
        assert_eq!(gix_diff_text(d, false).unwrap(), "");
        assert_eq!(gix_diff_text(d, true).unwrap(), "");
        let repo = gix::discover(d).unwrap();
        assert!(gix_status_entries(&repo).unwrap().is_empty());

        // Move the submodule's HEAD, retarget the symlink, edit a file, and
        // make another modified file unreadable.
        std::fs::write(top.join("sub/s.txt"), "s2\n").unwrap();
        git(&top.join("sub"), &["commit", "-qam", "sub bump"]);
        std::fs::remove_file(top.join("link")).unwrap();
        std::os::unix::fs::symlink("elsewhere", top.join("link")).unwrap();
        std::fs::write(top.join("a.txt"), "a\nb\n").unwrap();
        let locked = top.join("locked.txt");
        std::fs::write(&locked, "changed!\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let diff = gix_diff_text(d, false).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(diff.contains("diff --git a/a.txt b/a.txt\n"), "{diff}");
        assert!(diff.contains("+b\n"), "{diff}");
        assert!(diff.contains("diff --git a/link b/link\n"), "{diff}");
        assert!(
            diff.contains("-a.txt\n") && diff.contains("+elsewhere\n"),
            "{diff}"
        );
        assert!(diff.contains("diff --git a/sub b/sub\n"), "{diff}");
        let sub_head = gix::open(top.join("sub"))
            .unwrap()
            .head_id()
            .unwrap()
            .detach();
        assert!(
            diff.contains(&format!("+Subproject commit {}\n", sub_head.to_hex())),
            "{diff}"
        );

        let status = gix_status_entries(&repo).unwrap();
        let y_of = |p: &str| status.iter().find(|e| e.path == p).map(|e| e.y);
        assert_eq!(y_of("sub"), Some('M'));
        assert_eq!(y_of("link"), Some('M'));
        assert!(status.iter().all(|e| !e.path.starts_with("sub/")));

        // Staged submodule bump renders as a Subproject hunk, never a blob read.
        git(&top, &["add", "sub"]);
        let cached = gix_diff_text(d, true).unwrap();
        assert!(cached.contains("diff --git a/sub b/sub\n"), "{cached}");
        assert!(
            cached.contains(&format!("+Subproject commit {}\n", sub_head.to_hex())),
            "{cached}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn status_map(d: &str) -> std::collections::BTreeMap<String, String> {
        status_rows(d)
            .into_iter()
            .map(|r| (r[3..].to_string(), r[..2].to_string()))
            .collect()
    }

    fn status_rows(d: &str) -> Vec<String> {
        let repo = gix::discover(d).unwrap();
        gix_status_entries(&repo)
            .unwrap()
            .into_iter()
            .map(|e| format!("{}{} {}", e.x, e.y, e.path))
            .collect()
    }

    fn fresh_repo(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("macros-gix-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        root
    }

    /// Unmerged paths are `UU`/`AA` (not a staged `D`), and the staged diff
    /// shows nothing for them.
    #[test]
    fn status_reports_conflicts_like_git() {
        let root = fresh_repo("conflict");
        let d = root.to_str().unwrap();
        std::fs::write(root.join("both.txt"), "base\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "base"]);
        git(&root, &["checkout", "-qb", "other"]);
        std::fs::write(root.join("both.txt"), "theirs\n").unwrap();
        std::fs::write(root.join("new.txt"), "theirs\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "theirs"]);
        git(&root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("both.txt"), "ours\n").unwrap();
        std::fs::write(root.join("new.txt"), "ours\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "ours"]);
        // The merge conflicts (non-zero exit), so don't assert success.
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "merge",
                "-q",
                "other",
            ])
            .output();

        let st = status_map(d);
        assert_eq!(st.get("both.txt").map(String::as_str), Some("UU"), "{st:?}");
        assert_eq!(st.get("new.txt").map(String::as_str), Some("AA"), "{st:?}");
        let cached = gix_diff_text(d, true).unwrap();
        assert!(!cached.contains("both.txt"), "{cached}");
        assert!(!cached.contains("new.txt"), "{cached}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `git rm --cached` → untracked; `.ignore` files don't hide anything;
    /// a nested repository collapses to one `dir/` entry.
    #[test]
    fn status_untracked_matches_git() {
        let root = fresh_repo("untracked");
        let d = root.to_str().unwrap();
        std::fs::write(root.join("foo"), "x\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "init"]);
        git(&root, &["rm", "-q", "--cached", "foo"]);
        std::fs::write(root.join(".ignore"), "hidden.txt\n").unwrap();
        std::fs::write(root.join("hidden.txt"), "x\n").unwrap();
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        git(&nested, &["init", "-q"]);
        std::fs::write(nested.join("inner.txt"), "x\n").unwrap();

        // git prints the staged deletion and the untracked copy as two rows,
        // untracked last.
        let rows = status_rows(d);
        let del = rows.iter().position(|r| r == "D  foo");
        let unt = rows.iter().position(|r| r == "?? foo");
        assert!(del.is_some() && unt.is_some() && del < unt, "{rows:?}");
        let st = status_map(d);
        assert_eq!(
            st.get("hidden.txt").map(String::as_str),
            Some("??"),
            "{st:?}"
        );
        assert_eq!(st.get("nested/").map(String::as_str), Some("??"), "{st:?}");
        assert!(!st.contains_key("nested/inner.txt"), "{st:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `chmod +x` with identical content is a change, unstaged and staged.
    #[cfg(unix)]
    #[test]
    fn mode_only_changes_show_in_status_and_diff() {
        use std::os::unix::fs::PermissionsExt;
        let root = fresh_repo("mode");
        let d = root.to_str().unwrap();
        let f = root.join("run.sh");
        std::fs::write(&f, "echo hi\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "init"]);
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(status_map(d).get("run.sh").map(String::as_str), Some(" M"));
        let diff = gix_diff_text(d, false).unwrap();
        assert_eq!(
            diff,
            "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n"
        );

        git(&root, &["add", "run.sh"]);
        assert_eq!(status_map(d).get("run.sh").map(String::as_str), Some("M "));
        assert_eq!(gix_diff_text(d, false).unwrap(), "");
        let cached = gix_diff_text(d, true).unwrap();
        assert_eq!(
            cached,
            "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A tag pointing at a tree must not blank `--all` log output.
    #[test]
    fn log_decorated_all_skips_non_commit_tips() {
        let root = fresh_repo("tagtree");
        let d = root.to_str().unwrap();
        std::fs::write(root.join("a"), "a\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "first"]);
        git(&root, &["tag", "treetag", "HEAD^{tree}"]);
        let rows = gix_log_decorated(d, true, 10).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].ends_with("first"), "{rows:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn index_mode_str_distinguishes_gitlink_from_symlink() {
        use gix::index::entry::Mode;
        assert_eq!(index_mode_str(Mode::COMMIT), "160000");
        assert_eq!(index_mode_str(Mode::SYMLINK), "120000");
        assert_eq!(index_mode_str(Mode::FILE_EXECUTABLE), "100755");
        assert_eq!(index_mode_str(Mode::FILE), "100644");
    }

    /// Run git with a hermetic config (no user/system settings like
    /// `blame.showRoot` or `core.abbrev` leaking in) and return stdout.
    fn git_out(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(env.iter().copied())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// `gix-blame-text` matches `git blame --date=short` byte-for-byte: root
    /// boundary marker, author padding, the author's own timezone for the date,
    /// right-aligned line numbers, `.mailmap`, and a final line with no newline.
    #[test]
    fn blame_text_matches_git() {
        let root =
            std::env::temp_dir().join(format!("macros-gix-blametext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_out(&root, &[], &["init", "-q", "-b", "main"]);
        let commit = |name: &str, date: &str, msg: &str| {
            let env = [
                ("GIT_AUTHOR_NAME", name),
                ("GIT_AUTHOR_EMAIL", "a@a"),
                ("GIT_AUTHOR_DATE", date),
                ("GIT_COMMITTER_NAME", name),
                ("GIT_COMMITTER_EMAIL", "a@a"),
                ("GIT_COMMITTER_DATE", date),
            ];
            git_out(&root, &env, &["add", "-A"]);
            git_out(&root, &env, &["commit", "-qm", msg]);
        };
        let body: String = (1..=11).map(|i| format!("line {i}\n")).collect();
        std::fs::write(root.join("f.txt"), &body).unwrap();
        // 23:30 at -05:00 is already the next day in UTC: the date must be the
        // author's local one.
        commit("Al", "2024-03-01T23:30:00-05:00", "root");
        let edited = body.replace("line 5\n", "five\n") + "tail";
        std::fs::write(root.join("f.txt"), &edited).unwrap();
        commit("Bartholomew", "2024-06-15T08:00:00+02:00", "edit");

        // A committed .mailmap renames "Al" — git blame shows the mapped name.
        std::fs::write(root.join(".mailmap"), "Alfred Mapped <a@a> Al <a@a>\n").unwrap();
        commit("Bartholomew", "2024-06-16T08:00:00+02:00", "mailmap");

        let d = root.to_str().unwrap();
        let want = git_out(&root, &[], &["blame", "--date=short", "--", "f.txt"]);
        assert!(want.contains("Alfred Mapped"), "{want}");
        assert_eq!(gix_blame_text(d, "f.txt").unwrap(), want);
        assert!(gix_blame(d, "f.txt").unwrap()[0].contains("\tAlfred Mapped\t"));

        // Modified file → "" so magit falls back to git's working-tree blame.
        std::fs::write(root.join("f.txt"), "dirty\n").unwrap();
        assert_eq!(gix_blame_text(d, "f.txt").unwrap(), "");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `gix-git-dir` matches `git rev-parse --absolute-git-dir`, including from a
    /// subdirectory and in a linked worktree (where `.git` is a file).
    #[test]
    fn git_dir_matches_rev_parse() {
        let root = fresh_repo("gitdir");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("f.txt"), "x\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "init"]);
        let wt = root.with_file_name(format!("macros-gix-gitdir-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        git(
            &root,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "wt"],
        );

        let canon = |p: &str| std::fs::canonicalize(p.trim_end()).unwrap();
        for dir in [root.clone(), root.join("sub"), wt.clone()] {
            let want = git_out(&dir, &[], &["rev-parse", "--absolute-git-dir"]);
            let got = gix_git_dir(dir.to_str().unwrap());
            assert!(std::path::Path::new(&got).is_absolute(), "{got}");
            assert_eq!(canon(&got), canon(&want), "{dir:?}");
        }
        assert!(gix_git_dir(wt.to_str().unwrap()).contains("worktrees"));
        let outside = std::env::temp_dir().join(format!("macros-gix-nogit-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        // temp_dir itself could sit inside a repo on odd setups; only assert
        // when git agrees there is none.
        let in_repo = std::process::Command::new("git")
            .arg("-C")
            .arg(&outside)
            .args(["rev-parse", "--git-dir"])
            .output()
            .unwrap()
            .status
            .success();
        if !in_repo {
            assert_eq!(gix_git_dir(outside.to_str().unwrap()), "");
        }
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }
}
