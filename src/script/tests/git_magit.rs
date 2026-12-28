use super::helpers::{TestGitRepo, load_with_deps};
use super::*;
use crate::git::*;

/// Rename porcelain entries ("OLD -> NEW") split into real pathspecs so git
/// add/reset/checkout don't get the literal arrow string as one path.
#[test]
fn magit_rename_pathspecs() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "magit");
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();
    // Rename: both sides, NEW is the on-disk path.
    assert_eq!(
        v(r#"(string-join (magit-pathspecs "a/old.svg -> a/new.svg") "|")"#),
        "\"a/old.svg|a/new.svg\""
    );
    assert_eq!(
        v(r#"(magit-newpath "a/old.svg -> a/new.svg")"#),
        "\"a/new.svg\""
    );
    // Plain path: a single pathspec, unchanged.
    assert_eq!(
        v(r#"(string-join (magit-pathspecs "a/plain.txt") "|")"#),
        "\"a/plain.txt\""
    );
    assert_eq!(v(r#"(magit-newpath "a/plain.txt")"#), "\"a/plain.txt\"");
}

/// C-g (magit-keyboard-quit) kills a live async push/pull via the lib-async
/// "magit" lane; with nothing running it falls back to plain keyboard-quit.
#[test]
fn magit_keyboard_quit_cancels_async_git() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "magit");

    // Idle — no live git subprocess: the ordinary quit.
    assert!(matches!(
        engine
            .eval("(magit-keyboard-quit)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::KeyboardQuit]
    ));

    // A push is in flight (seed the lane as magit-run-async does): C-g
    // kills that process instead of quitting, and flags the run as
    // cancelled so the exit callback won't report failure.
    engine
        .eval(r#"(async-lane-run "magit" "/bin/sh" (list) 'magit-async-output 'magit-async-exit)"#)
        .unwrap();
    assert!(matches!(
        engine
            .eval("(magit-keyboard-quit)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::KillProcess { .. }]
    ));
    assert_eq!(
        engine
            .eval(r#"(if (async-lane-cancelled? "magit") "y" "n")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"y\"")
    );
    // The exit callback's async-lane-finish reports the cancel and frees
    // the lane for the next push.
    assert_eq!(
        engine
            .eval(r#"(if (async-lane-finish "magit") "y" "n")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"y\"")
    );
    assert_eq!(
        engine
            .eval(r#"(if (async-lane-live? "magit") "y" "n")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"n\"")
    );
}

/// The lib-async lane lifecycle: run spawns and marks the lane live, a
/// second run is refused while live, cancel kills by id, finish frees.
#[test]
fn async_lane_lifecycle() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/lib-async.scm"))
        .unwrap();
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();

    // Run: enqueues MakeProcess, lane goes live.
    assert!(matches!(
        engine
            .eval(r#"(async-lane-run "t" "/bin/sh" (list) 'out 'exit)"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::MakeProcess { .. }]
    ));
    assert_eq!(v(r#"(if (async-lane-live? "t") "y" "n")"#), "\"y\"");

    // A second run on a live lane is refused: a message, no MakeProcess.
    assert!(matches!(
        engine
            .eval(r#"(async-lane-run "t" "/bin/sh" (list) 'out 'exit)"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::Message(_)]
    ));

    // Cancel kills the recorded process id and marks the lane cancelled.
    assert!(matches!(
        engine
            .eval(r#"(async-lane-cancel "t")"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::KillProcess { .. }]
    ));
    assert_eq!(v(r#"(if (async-lane-cancelled? "t") "y" "n")"#), "\"y\"");

    // Finish (the exit callback) reports the cancel and frees the lane.
    assert_eq!(v(r#"(if (async-lane-finish "t") "y" "n")"#), "\"y\"");
    assert_eq!(v(r#"(if (async-lane-live? "t") "y" "n")"#), "\"n\"");
    // A finish after a natural (uncancelled) exit reports #f.
    engine
        .eval(r#"(async-lane-run "t" "/bin/sh" (list) 'out 'exit)"#)
        .unwrap();
    assert_eq!(v(r#"(if (async-lane-finish "t") "y" "n")"#), "\"n\"");

    // Idle lane: cancel is a no-op #f, and the quit helper falls back to
    // the ordinary keyboard-quit.
    assert_eq!(v(r#"(if (async-lane-cancel "t") "y" "n")"#), "\"n\"");
    assert!(matches!(
        engine
            .eval(r#"(async-lane-quit "t")"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::KeyboardQuit]
    ));
}

/// The evil overlay binds vim motions for magit WITHOUT removing magit's
/// own single-key commands from the base keymap. `g g` / `g r` coexist with
/// the base `g` = refresh: under evil the dispatch prefers the overlay
/// prefix (so `g g` reaches the top), and with evil OFF the base `g` still
/// refreshes, untouched. `0` / `^` are exposed because magit leaves them free
/// (`$` stays `magit-process-buffer`, matching evil-collection).
#[test]
fn magit_evil_overlay_motions() {
    let (engine, _rx) = ScriptEngine::new();
    let cmds = load_with_deps(&engine, "magit").commands;
    let bound = |mode: &str, key: &str, cmd: &str| {
        cmds.iter().any(|c| {
            matches!(c, EditorCommand::DefineKey(m, s, x)
            if m == mode && s == key && x == cmd)
        })
    };
    // Overlay (evil-only) motions: top/bottom, relocated refresh, line-start.
    assert!(bound(
        "evil-normal:magit-status",
        "g g",
        "evil-goto-first-line"
    ));
    assert!(bound(
        "evil-normal:magit-status",
        "shift-g",
        "evil-goto-last-line"
    ));
    assert!(bound("evil-normal:magit-status", "g r", "magit-refresh"));
    assert!(bound(
        "evil-normal:magit-status",
        "0",
        "move-beginning-of-line"
    ));
    assert!(bound(
        "evil-normal:magit-status",
        "^",
        "evil-first-non-blank"
    ));
    // Base keymap unchanged: single `g` still refreshes (the evil-off path),
    // and `$` is magit's process buffer, never an end-of-line motion.
    assert!(bound("magit-status", "g", "magit-refresh"));
    assert!(bound("magit-status", "$", "magit-process-buffer"));
}

/// The `## …` branch header from `git status --branch` parses into
/// (branch upstream ahead behind) — replacing 3 separate git spawns.
#[test]
fn magit_branch_line_parse() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "magit");
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();
    let pipe = |line: &str| format!(r#"(string-join (magit-parse-branch-line "{line}") "|")"#);
    // No upstream.
    assert_eq!(v(&pipe("## main")), "\"main||0|0\"");
    // Upstream, in sync.
    assert_eq!(
        v(&pipe("## main...origin/main")),
        "\"main|origin/main|0|0\""
    );
    // Both ahead and behind.
    assert_eq!(
        v(&pipe("## main...origin/main [ahead 1, behind 2]")),
        "\"main|origin/main|1|2\""
    );
    // One-sided.
    assert_eq!(
        v(&pipe("## main...origin/main [ahead 3]")),
        "\"main|origin/main|3|0\""
    );
    assert_eq!(
        v(&pipe("## main...origin/main [behind 4]")),
        "\"main|origin/main|0|4\""
    );
    // Fresh repo and detached HEAD.
    assert_eq!(v(&pipe("## No commits yet on main")), "\"main||0|0\"");
    assert_eq!(v(&pipe("## HEAD (no branch)")), "\"HEAD (detached)||0|0\"");
}

/// The expanded magit command set builds its transient menus.
#[test]
fn magit_transients_build() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "magit");
    // Build transients as if invoked from inside a magit buffer, so the
    // repo-association guard (which refuses fileless buffers like *scratch*)
    // short-circuits and we exercise the transient structure itself.
    engine.set_snapshot(EditorSnapshot {
        name: "*magit*".into(),
        ..Default::default()
    });

    match engine
        .eval("(magit-branch-popup)")
        .unwrap()
        .commands
        .as_slice()
    {
        [EditorCommand::Transient { title, columns, .. }] => {
            assert_eq!(title, "Branch");
            let rows: Vec<_> = columns.iter().flat_map(|c| &c.rows).collect();
            // checkout, checkout-remote, create, set-upstream, rename, delete
            assert_eq!(rows.len(), 6);
        }
        other => panic!("expected a Transient, got {other:?}"),
    }
    // The dispatch menu lists the command groups; Push uses the raw `shift-p`
    // chord (prettified to "P" only at display time).
    match engine.eval("(magit-dispatch)").unwrap().commands.as_slice() {
        [EditorCommand::Transient { title, columns, .. }] => {
            assert_eq!(title, "Magit");
            let rows: Vec<_> = columns.iter().flat_map(|c| &c.rows).collect();
            assert!(rows.iter().any(|r| r.key == "shift-p" && r.label == "Push"));
            assert!(rows.iter().any(|r| r.command == "magit-stash-popup"));
        }
        other => panic!("expected a Transient, got {other:?}"),
    }
}

/// magit diff line classification + sub-line accent byte offsets.
#[test]
fn magit_diff_rendering() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "magit");

    // Face classification.
    for (line, face) in [
        ("@@ -1 +1 @@", "magit-hunk"),
        ("+added", "magit-added"),
        ("-removed", "magit-removed"),
        (" context", "magit-context"),
    ] {
        assert_eq!(
            engine
                .eval(&format!("(magit-diff-face {line:?})"))
                .unwrap()
                .value
                .as_deref(),
            Some(&*format!("\"{face}\"")),
        );
    }

    // Accent byte offsets: "Head!" is 5 bytes + newline = 6, so the next
    // line's "+" marker accent is byte [6, 7).
    engine.eval("(section-begin)").unwrap();
    engine
        .eval(r#"(magit-emit "Head!" "magit-section-heading")"#)
        .unwrap();
    engine.eval(r#"(magit-emit-diff-line "+x")"#).unwrap();
    assert_eq!(
        engine
            .eval("(nth (car *section-accents*) 0)")
            .unwrap()
            .value
            .as_deref(),
        Some("6")
    );
    assert_eq!(
        engine
            .eval("(nth (car *section-accents*) 1)")
            .unwrap()
            .value
            .as_deref(),
        Some("7")
    );
    assert_eq!(
        engine
            .eval("(nth (car *section-accents*) 2)")
            .unwrap()
            .value
            .as_deref(),
        Some("\"magit-add-marker\"")
    );

    // utf8-length counts BYTES, not chars (é = 2 bytes) — accent offsets stay
    // correct after multibyte lines.
    assert_eq!(
        engine
            .eval(r#"(utf8-length "café")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("5")
    );
}

/// Inline-blame: `git blame --line-porcelain` parses into per-line records,
/// the age helpers humanize/tint by author-time, and uncommitted lines are
/// recognized.
#[test]
fn magit_blame_porcelain() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "magit");
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();

    // Two commits over three lines (lines 1-2 share a commit; line 3 differs),
    // built as the list of porcelain lines the parser consumes. Each block ends
    // with the tab-prefixed content line.
    engine
        .eval(
            r#"(define blame-sample (list
                 "abc1234500000000000000000000000000000000 1 1 2"
                 "author Alice"
                 "author-time 100"
                 "summary First commit subject"
                 "filename f.txt"
                 "\tline one"
                 "abc1234500000000000000000000000000000000 2 2"
                 "author Alice"
                 "author-time 100"
                 "summary First commit subject"
                 "filename f.txt"
                 "\tline two"
                 "def4567800000000000000000000000000000000 3 3 1"
                 "author Bob"
                 "author-time 200"
                 "summary Second commit"
                 "filename f.txt"
                 "\tline three"))
               (define blame-recs (magit-blame-parse blame-sample))"#,
        )
        .unwrap();

    // One record per source line, in file order.
    assert_eq!(v("(length blame-recs)"), "3");
    // Record 1: line 1, Alice's commit, summary carried through.
    assert_eq!(v("(magit-blame-rec-line (list-ref blame-recs 0))"), "1");
    assert_eq!(v("(list-ref (list-ref blame-recs 0) 2)"), "\"Alice\"");
    assert_eq!(
        v("(list-ref (list-ref blame-recs 0) 4)"),
        "\"First commit subject\""
    );
    // Lines 1-2 share a SHA; line 3 is a different commit (so the collapse in
    // `magit-blame-annotate` will annotate lines 1 and 3, not line 2).
    assert_eq!(
        v(
            "(equal? (magit-blame-rec-sha (list-ref blame-recs 0)) (magit-blame-rec-sha (list-ref blame-recs 1)))"
        ),
        "#t"
    );
    assert_eq!(
        v(
            "(equal? (magit-blame-rec-sha (list-ref blame-recs 1)) (magit-blame-rec-sha (list-ref blame-recs 2)))"
        ),
        "#f"
    );

    // Header detection: a 40-hex SHA header is recognized; a key line is not.
    assert_eq!(
        v(r#"(magit-blame-hex40? "abc1234500000000000000000000000000000000 1 1 2")"#),
        "#t"
    );
    assert_eq!(v(r#"(magit-blame-hex40? "author Alice")"#), "#f");

    // Ancient epochs (1970) humanize to "years ago" and tint old.
    assert_eq!(
        v(r#"(ends-with? (magit-blame-humanize 100) "years ago")"#),
        "#t"
    );
    assert_eq!(v("(magit-blame-age-face 100)"), "\"magit-blame-old\"");

    // Uncommitted (all-zero SHA) is recognized and rendered plainly.
    assert_eq!(
        v(
            r#"(magit-blame-uncommitted? (list 1 "0000000000000000000000000000000000000000" "Not Committed Yet" 0 ""))"#
        ),
        "#t"
    );
    assert_eq!(
        v(
            r#"(magit-blame-rec-suffix (list 1 "0000000000000000000000000000000000000000" "Not Committed Yet" 0 ""))"#
        ),
        "\"  Not committed yet\""
    );
    // A committed record's suffix carries short-hash, author, and summary.
    assert_eq!(
        v(r#"(string-contains? (magit-blame-rec-suffix (list-ref blame-recs 0)) "abc12345")"#),
        "#t"
    );
    assert_eq!(
        v(
            r#"(string-contains? (magit-blame-rec-suffix (list-ref blame-recs 0)) "First commit subject")"#
        ),
        "#t"
    );
}

mod magit_e2e {
    use super::*;
    #[test]
    fn magit_render_parses_real_diffs() {
        // Build a temp repo with a staged add + an unstaged modification.
        let dir = TestGitRepo::new("magit-e2e");
        let d = dir.str_path();
        let git = |args: &[&str]| {
            dir.git(args);
        };
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-qm", "init"]);
        std::fs::write(dir.join("a.txt"), "one\nCHANGED\n").unwrap(); // unstaged mod
        std::fs::write(dir.join("b.txt"), "new\n").unwrap();
        git(&["add", "b.txt"]); // staged add

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        engine.eval(&format!("(set! *magit-dir* {d:?})")).unwrap();

        // Bodies are lazy: an all-collapsed render parses no hunks at all.
        engine.eval("(magit-render)").unwrap();
        assert_eq!(
            engine
                .eval("(length *magit-hunks*)")
                .unwrap()
                .value
                .as_deref(),
            Some("0"),
            "collapsed render builds no hunk bodies"
        );

        // Expand a.txt (unstaged) → its diff body renders on the next render.
        engine
            .eval(r#"(set! *magit-expanded* (list (cons "unstaged" "a.txt")))"#)
            .unwrap();
        engine.eval("(magit-render)").unwrap();

        // Both files appear as sections; the unstaged one has a real diff body.
        assert!(
            engine
                .eval("(length *magit-sections*)")
                .unwrap()
                .value
                .unwrap()
                .parse::<i64>()
                .unwrap()
                >= 2
        );
        // a.txt (unstaged) has body lines (body-end > body-start) and accents.
        let accents = engine
            .eval("(length *section-accents*)")
            .unwrap()
            .value
            .unwrap();
        assert!(
            accents.parse::<i64>().unwrap() >= 2,
            "expected +/- accents, got {accents}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod magit_hunk_e2e {
    use super::*;
    #[test]
    fn hunk_staging_against_real_git() {
        let dir = TestGitRepo::new("hunk-e2e");
        let d = dir.str_path();
        let git = |args: &[&str]| {
            dir.git(args);
        };
        std::fs::write(dir.join("f.txt"), "a\nb\nc\nd\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-qm", "init"]);
        std::fs::write(dir.join("f.txt"), "a\nCHANGED\nc\nd\n").unwrap(); // one unstaged hunk

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        engine.eval(&format!("(set! *magit-dir* {d:?})")).unwrap();
        // Bodies are lazy — expand f.txt so its hunks are parsed + recorded.
        engine
            .eval(r#"(set! *magit-expanded* (list (cons "unstaged" "f.txt")))"#)
            .unwrap();
        engine.eval("(magit-render)").unwrap();

        // The diff parsed into at least one hunk with a header + @@ text.
        assert!(
            engine
                .eval("(length *magit-hunks*)")
                .unwrap()
                .value
                .unwrap()
                .parse::<i64>()
                .unwrap()
                >= 1
        );
        assert_eq!(
            engine
                .eval(r#"(starts-with? (nth (car *magit-hunks*) 2) "diff --git")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "hunk carries the file header"
        );

        // Stage the hunk → it moves to the index, nothing left unstaged.
        assert_eq!(
            engine
                .eval("(magit-apply-hunk (car *magit-hunks*) #t #f)")
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "git apply --cached succeeded"
        );
        assert_eq!(
            engine
                .eval(r#"(string-contains? (git (list "diff" "--cached" "--name-only")) "f.txt")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "the hunk is now staged"
        );
        assert_eq!(
            engine
                .eval(r#"(equal? (trim-end (git (list "diff" "--name-only"))) "")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "nothing left unstaged"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn section_header_staging_against_real_git() {
        let dir = std::env::temp_dir().join(format!("macros-section-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap();
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        // Committed file we then modify (→ unstaged), plus two untracked files.
        std::fs::write(dir.join("a.txt"), "a\nb\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-qm", "init"]);
        std::fs::write(dir.join("a.txt"), "a\nCHANGED\n").unwrap(); // unstaged mod
        std::fs::write(dir.join("u1.txt"), "1\n").unwrap(); // untracked
        std::fs::write(dir.join("u2.txt"), "2\n").unwrap(); // untracked

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        engine.eval(&format!("(set! *magit-dir* {d:?})")).unwrap();
        engine.eval("(magit-render)").unwrap();

        // Each section header was recorded with its type, and the line→type
        // lookup resolves on the exact header line.
        let untracked_head = engine
            .eval("(car (filter (lambda (h) (equal? (cdr h) \"untracked\")) *magit-headings*))")
            .unwrap();
        assert!(
            untracked_head.value.is_some(),
            "an untracked header line was recorded"
        );
        assert_eq!(
            engine
                .eval(
                    "(magit-heading-type-at-line \
                       (car (car (filter (lambda (h) (equal? (cdr h) \"untracked\")) \
                                         *magit-headings*))))"
                )
                .unwrap()
                .value
                .as_deref(),
            Some("\"untracked\""),
            "the recorded untracked header line resolves back to \"untracked\""
        );

        // An untracked file's body comes straight from read-file (no
        // subprocess): a synthesized @@ header plus "+"-prefixed lines.
        assert_eq!(
            engine
                .eval(r#"(string-join (magit-untracked-diff "u1.txt") "|")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("\"@@ -0,0 +1,1 @@|+1\""),
            "untracked body is read + rendered as added lines"
        );

        // `s` on the "Untracked files" header stages every untracked file.
        assert_eq!(
            engine
                .eval(r#"(length (magit-files-of-type "untracked"))"#)
                .unwrap()
                .value
                .as_deref(),
            Some("2"),
            "both untracked files are in the section"
        );
        engine.eval(r#"(magit-stage-section "untracked")"#).unwrap();
        assert_eq!(
            engine
                .eval(r#"(equal? (trim-end (git (list "ls-files" "--others" "--exclude-standard"))) "")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "no untracked files remain after staging the section"
        );
        for f in ["u1.txt", "u2.txt"] {
            assert_eq!(
                engine
                    .eval(&format!(
                        r#"(string-contains? (git (list "diff" "--cached" "--name-only")) "{f}")"#
                    ))
                    .unwrap()
                    .value
                    .as_deref(),
                Some("#t"),
                "{f} is now staged"
            );
        }

        // `s` on the "Unstaged changes" header stages every unstaged change.
        engine.eval("(magit-render)").unwrap();
        engine.eval(r#"(magit-stage-section "unstaged")"#).unwrap();
        assert_eq!(
            engine
                .eval(r#"(equal? (trim-end (git (list "diff" "--name-only"))) "")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "nothing left unstaged after staging the section"
        );

        // `u` on the "Staged changes" header unstages the whole section.
        engine.eval("(magit-render)").unwrap();
        engine.eval("(magit-unstage-section)").unwrap();
        assert_eq!(
            engine
                .eval(r#"(equal? (trim-end (git (list "diff" "--cached" "--name-only"))) "")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#t"),
            "nothing left staged after unstaging the section"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod gix_e2e {
    use super::*;
    #[test]
    fn blame_log_and_toplevel_against_real_git() {
        let dir = TestGitRepo::new("gix-e2e");
        let d = dir.str_path();
        let name = dir.file_name().unwrap().to_str().unwrap().to_string();
        let git = |args: &[&str]| {
            dir.git(args);
        };
        // Commit 1 "init": original two lines.
        std::fs::write(dir.join("f.txt"), "one\ntwo\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-qm", "init"]);
        // Commit 2 "second": rewrite line 2 and append a third line.
        std::fs::write(dir.join("f.txt"), "one\nTWO\nthree\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-qm", "second"]);
        // Pin the branch name so the merge step below is git-version-independent.
        git(&["branch", "-M", "main"]);

        let (engine, _rx) = ScriptEngine::new();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

        // gix-toplevel resolves the work-tree root; "" for a non-repo path.
        assert_eq!(
            v(&format!("(ends-with? (gix-toplevel {d:?}) {name:?})")),
            "#t",
            "toplevel points at the repo root"
        );
        assert_eq!(
            v(r#"(equal? (gix-toplevel "/no/such/repo/xyz") "")"#),
            "#t",
            "non-repo path yields empty string"
        );

        // gix-branch returns the short checked-out branch; "" outside a repo.
        assert_eq!(
            v(&format!(r#"(equal? (gix-branch {d:?}) "main")"#)),
            "#t",
            "branch reports the checked-out branch name"
        );
        assert_eq!(
            v(r#"(equal? (gix-branch "/no/such/repo/xyz") "")"#),
            "#t",
            "non-repo path yields empty branch"
        );

        // gix-log: two commits, newest first.
        assert_eq!(v(&format!("(length (gix-log {d:?} 10))")), "2");
        assert_eq!(
            v(&format!(
                r#"(string-contains? (list-ref (gix-log {d:?} 10) 0) "second")"#
            )),
            "#t",
            "newest commit first"
        );
        assert_eq!(
            v(&format!(
                r#"(string-contains? (list-ref (gix-log {d:?} 10) 1) "init")"#
            )),
            "#t",
            "oldest commit last"
        );
        // The count caps at `n`.
        assert_eq!(v(&format!("(length (gix-log {d:?} 1))")), "1");

        // HEAD subject / full message, and oneline log for the recent-commits view.
        assert_eq!(v(&format!("(gix-head-subject {d:?})")), "\"second\"");
        // Full message keeps git's trailing newline, like `log -1 --format=%B`.
        assert_eq!(v(&format!("(gix-head-message {d:?})")), "\"second\\n\"");
        assert_eq!(v(&format!("(length (gix-log-oneline {d:?} 10))")), "2");
        assert_eq!(
            v(&format!(
                r#"(string-contains? (list-ref (gix-log-oneline {d:?} 10) 0) "second")"#
            )),
            "#t",
            "oneline newest first"
        );

        // gix-blame: one row per committed line, attributed to the right commit.
        let blame = format!(r#"(gix-blame {d:?} "f.txt")"#);
        assert_eq!(v(&format!("(length {blame})")), "3", "three lines blamed");
        // Line 1 ("one") is unchanged since "init".
        assert_eq!(
            v(&format!(r#"(starts-with? (list-ref {blame} 0) "1\t")"#)),
            "#t"
        );
        assert_eq!(
            v(&format!(
                r#"(string-contains? (list-ref {blame} 0) "init")"#
            )),
            "#t",
            "line 1 came from the init commit"
        );
        // Lines 2 and 3 were introduced by "second".
        assert_eq!(
            v(&format!(r#"(starts-with? (list-ref {blame} 1) "2\t")"#)),
            "#t"
        );
        assert_eq!(
            v(&format!(
                r#"(string-contains? (list-ref {blame} 1) "second")"#
            )),
            "#t",
            "line 2 was rewritten by the second commit"
        );
        assert_eq!(
            v(&format!(
                r#"(string-contains? (list-ref {blame} 2) "second")"#
            )),
            "#t",
            "line 3 was added by the second commit"
        );
        // Rich row shape: LINE \t SHA \t AUTHOR \t EPOCH \t SUMMARY (5 fields),
        // with a numeric author-time epoch in field 3.
        assert_eq!(
            v(&format!(
                r#"(length (split-many (list-ref {blame} 0) "\t"))"#
            )),
            "5"
        );
        assert_eq!(
            v(&format!(
                r#"(if (string->number (list-ref (split-many (list-ref {blame} 0) "\t") 3)) #t #f)"#
            )),
            "#t",
            "field 3 is a Unix epoch"
        );
        // Alignment guard: a working-tree edit makes gix bail (magit then falls
        // back to git blame); restoring the file re-enables gix.
        std::fs::write(dir.join("f.txt"), "one\nDIRTY\nthree\n").unwrap();
        assert_eq!(
            v(&format!("(length {blame})")),
            "0",
            "modified file → gix yields nothing (git fallback)"
        );
        std::fs::write(dir.join("f.txt"), "one\nTWO\nthree\n").unwrap(); // restore to HEAD
        assert_eq!(
            v(&format!("(length {blame})")),
            "3",
            "clean again → gix blames"
        );

        // Ref listings: add a branch, a tag, and a remote, then check gix sees them.
        git(&["branch", "feature"]);
        git(&["tag", "v1"]);
        git(&["remote", "add", "origin", "https://example.com/r.git"]);
        assert_ne!(
            v(&format!(r#"(member "feature" (gix-branches {d:?}))"#)),
            "#f",
            "feature branch listed"
        );
        assert_ne!(
            v(&format!(r#"(member "v1" (gix-tags {d:?}))"#)),
            "#f",
            "tag listed"
        );
        assert_ne!(
            v(&format!(r#"(member "origin" (gix-remotes {d:?}))"#)),
            "#f",
            "remote listed"
        );
        // Clean repo: no in-progress merge or rebase.
        assert_eq!(v(&format!(r#"(gix-state {d:?})"#)), "\"\"");

        // gix-state reflects a real in-progress merge. Build a conflict.
        git(&["checkout", "-q", "-b", "other", "HEAD~1"]);
        std::fs::write(dir.join("f.txt"), "one\nOTHER\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-qm", "other-change"]);
        // Merging the divergent branches conflicts on line 2 → merge in progress.
        let mout = std::process::Command::new("git")
            .arg("-C")
            .arg(d)
            .args(["merge", "main"])
            .output()
            .unwrap();
        assert!(!mout.status.success(), "merge should conflict");
        assert_eq!(
            v(&format!(r#"(gix-state {d:?})"#)),
            "\"merge\"",
            "gix-state sees the in-progress merge"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod magit_quiet_refresh {
    use super::*;
    // A background refresh (e.g. after-save while editing elsewhere) renders the
    // status buffer in place via render-buffer-quiet; the interactive path keeps
    // the focus-switching render.
    #[test]
    fn quiet_flag_selects_inplace_render() {
        let dir = std::env::temp_dir().join(format!("macros-magitq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap().to_string();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap();
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-qm", "init"]);

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        engine.eval(&format!("(set! *magit-dir* {d:?})")).unwrap();

        // Interactive: focus-switching render-buffer.
        let cmds = engine
            .eval("(begin (set! *magit-quiet* #f) (magit-render))")
            .unwrap()
            .commands;
        assert!(
            cmds.iter().any(
                |c| matches!(c, EditorCommand::RenderBuffer { name, quiet: false, .. } if name == "*magit*")
            ),
            "interactive refresh uses render-buffer"
        );
        // ...and pins the cursor's screen row so the view doesn't jump.
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::ScrollCursorToRow(_))),
            "interactive refresh restores the on-screen row"
        );

        // Background: quiet, in-place render — and NO overlay commands (those
        // target the active buffer, which during after-save is the file).
        let cmds = engine
            .eval("(begin (set! *magit-quiet* #t) (magit-render))")
            .unwrap()
            .commands;
        assert!(
            cmds.iter().any(
                |c| matches!(c, EditorCommand::RenderBuffer { name, quiet: true, .. } if name == "*magit*")
            ),
            "background refresh uses render-buffer-quiet"
        );
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::OverlayFace { .. })),
            "quiet refresh must not push overlays onto the active buffer"
        );
        // The background path doesn't touch scroll (the active buffer is the file).
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::ScrollCursorToRow(_))),
            "background refresh must not scroll the active (file) buffer"
        );

        // Every render (re-)declares a recursive watch on the repo root, so
        // external changes drive the live refresh.
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditorCommand::WatchTree(owner, dirs) if owner == "magit" && dirs.iter().any(|p| p.contains(&name))
            )),
            "magit-render watches the repo root recursively"
        );

        // Toggling a FILE section re-renders (bodies are lazy — expanding must
        // build them) and pins the cursor's screen row via magit-render.
        std::fs::write(dir.join("a.txt"), "CHANGED\n").unwrap(); // unstaged mod
        engine.eval("(set! *magit-quiet* #f)").unwrap();
        engine.eval("(magit-render)").unwrap();
        // The test snapshot's point sits on line 0; alias it to a.txt's section
        // so magit-toggle-fold resolves a file heading there.
        engine
            .eval(r#"(set! *magit-sections* (list (list 0 "a.txt" "unstaged" 1 1)))"#)
            .unwrap();
        let cmds = engine.eval("(magit-toggle-fold)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditorCommand::RenderBuffer { text, quiet: false, .. } if text.contains("+CHANGED")
            )),
            "expanding a lazy section re-renders with its diff body"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::ScrollCursorToRow(_))),
            "fold toggle restores the on-screen row"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod gix_stash {
    use super::*;
    #[test]
    fn stash_list_and_view() {
        let dir = std::env::temp_dir().join(format!("macros-gixstash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("f.txt"), "base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        git(&["branch", "-M", "main"]);
        // No stashes yet → empty.
        assert!(gix_stash_list(d).unwrap().is_empty());
        // Two stashes.
        std::fs::write(dir.join("f.txt"), "edit1\n").unwrap();
        git(&["stash", "push", "-m", "first"]);
        std::fs::write(dir.join("f.txt"), "edit2\n").unwrap();
        git(&["stash", "push", "-m", "second"]);

        let list = gix_stash_list(d).unwrap();
        assert_eq!(list.len(), 2);
        assert!(
            list[0].starts_with("stash@{0}:"),
            "newest first: {}",
            list[0]
        );
        assert!(list[0].contains("second"), "stash@0 is the latest push");
        assert!(list[1].starts_with("stash@{1}:") && list[1].contains("first"));

        // The view path: gix-show must resolve `stash@{0}` (else RET on a stash
        // line would regress). If gix can't, this fails and we'd keep git.
        let show = gix_show(d, "stash@{0}").unwrap();
        assert!(show.starts_with("commit "), "gix-show resolves stash@{{0}}");

        // magit's stash picker gets the bare `stash@{N}` names from gix-stash-list,
        // matching `git stash list --format=%gd`.
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        engine.eval(&format!("(set! *magit-dir* {d:?})")).unwrap();
        assert_eq!(
            engine.eval("(magit-stash-refs)").unwrap().value.as_deref(),
            Some(r#"("stash@{0}" "stash@{1}")"#)
        );
        // `--format=%gd` output, for parity with what this replaced.
        let gd = git(&["stash", "list", "--format=%gd"]);
        assert_eq!(
            String::from_utf8_lossy(&gd.stdout),
            "stash@{0}\nstash@{1}\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod gix_log_views {
    use super::*;
    #[test]
    fn decorated_and_range_logs() {
        let dir = std::env::temp_dir().join(format!("macros-gixlogv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("f.txt"), "1\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "c1"]);
        git(&["branch", "-M", "main"]);
        git(&["tag", "v1"]);
        std::fs::write(dir.join("f.txt"), "2\n").unwrap();
        git(&["commit", "-qam", "c2"]);
        // Simulate an upstream behind HEAD by 1 commit.
        git(&["update-ref", "refs/remotes/origin/main", "HEAD~1"]);

        // Decorated log: newest first, HEAD/branch/tag decorations present.
        let log = gix_log_decorated(d, false, 10).unwrap();
        assert_eq!(log.len(), 2);
        assert!(log[0].contains("c2"), "newest first");
        assert!(
            log[1].contains("HEAD -> main") || log[1].contains("tag: v1"),
            "decorations on the first commit: {}",
            log[1]
        );
        assert!(log[1].contains("tag: v1"), "tag decoration");

        // Range: commits in HEAD not in origin/main (the unpushed c2).
        let unpushed = gix_log_range(d, "HEAD", "refs/remotes/origin/main", 10).unwrap();
        assert_eq!(unpushed.len(), 1, "one unpushed commit");
        assert!(unpushed[0].contains("c2"));
        // Nothing the other direction.
        let unpulled = gix_log_range(d, "refs/remotes/origin/main", "HEAD", 10).unwrap();
        assert_eq!(unpulled.len(), 0);

        // File history: add a second file in c2; its log has only that commit,
        // while f.txt's log has both commits that touched it.
        std::fs::write(dir.join("other.txt"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "c3 other"]);
        let f_hist = gix_log_file(d, "f.txt", 50).unwrap();
        assert_eq!(f_hist.len(), 2, "f.txt touched by c1 and c2");
        let o_hist = gix_log_file(d, "other.txt", 50).unwrap();
        assert_eq!(o_hist.len(), 1, "other.txt touched only by c3");
        assert!(o_hist[0].contains("c3 other"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod gix_status_view {
    use super::*;

    fn git(d: &str, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(d)
            .args(args)
            .output()
            .unwrap()
    }

    #[test]
    fn status_matches_git_porcelain() {
        let dir = std::env::temp_dir().join(format!("macros-gixstat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        git(d, &["init", "-q"]);
        git(d, &["config", "user.email", "t@t"]);
        git(d, &["config", "user.name", "t"]);
        std::fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(dir.join("a.txt"), "a1\n").unwrap();
        std::fs::write(dir.join("d.txt"), "d1\n").unwrap();
        std::fs::write(dir.join("keep.txt"), "k1\n").unwrap();
        // Nested files: the head tree then has directory (tree) entries, which
        // must NOT leak into the status as bogus `D <dir>` rows.
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        std::fs::write(dir.join("sub/s.txt"), "s1\n").unwrap();
        std::fs::write(dir.join("sub/deep/x.txt"), "x1\n").unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["branch", "-M", "main"]);

        // A spread of states: unstaged-M, staged-A, staged-D, untracked, ignored,
        // staged-then-modified (MM), plus a change and a delete inside subdirs.
        std::fs::write(dir.join("a.txt"), "a2\n").unwrap(); // " M"
        std::fs::write(dir.join("b.txt"), "b1\n").unwrap();
        git(d, &["add", "b.txt"]); // "A "
        git(d, &["rm", "-q", "d.txt"]); // "D "
        std::fs::write(dir.join("c.txt"), "c1\n").unwrap(); // "??"
        std::fs::write(dir.join("noise.log"), "x\n").unwrap(); // ignored → absent
        std::fs::write(dir.join("keep.txt"), "k2\n").unwrap();
        git(d, &["add", "keep.txt"]);
        std::fs::write(dir.join("keep.txt"), "k3\n").unwrap(); // "MM"
        std::fs::write(dir.join("sub/s.txt"), "s2\n").unwrap(); // " M" in subdir
        git(d, &["rm", "-q", "sub/deep/x.txt"]); // "D " in deeper subdir
        std::fs::write(dir.join("sub/u.txt"), "u1\n").unwrap(); // "??" in subdir

        let out = git(
            d,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--branch",
                "--untracked-files=all",
                "--no-renames",
            ],
        );
        let git_lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect();
        let gix_lines = gix_status(d).unwrap();

        // Header (branch line) must match exactly.
        assert_eq!(gix_lines[0], git_lines[0], "branch header");
        // Entries match as sets (porcelain order isn't lexical; we sort).
        let mut g: Vec<String> = git_lines[1..].to_vec();
        let mut x: Vec<String> = gix_lines[1..].to_vec();
        g.sort();
        x.sort();
        assert_eq!(x, g, "porcelain entries");
        // The ignored file is in neither.
        assert!(!gix_lines.iter().any(|l| l.contains("noise.log")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branch_header_upstream_and_ahead() {
        let dir = std::env::temp_dir().join(format!("macros-gixstatb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        git(d, &["init", "-q"]);
        git(d, &["config", "user.email", "t@t"]);
        git(d, &["config", "user.name", "t"]);
        std::fs::write(dir.join("f.txt"), "1\n").unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "-qm", "c1"]);
        git(d, &["branch", "-M", "main"]);
        std::fs::write(dir.join("f.txt"), "2\n").unwrap();
        git(d, &["commit", "-qam", "c2"]);
        // Configure an upstream a commit behind HEAD. `remote add` sets the fetch
        // refspec so the branch.merge→remote-tracking mapping resolves.
        git(d, &["remote", "add", "origin", "https://example.com/r.git"]);
        git(d, &["update-ref", "refs/remotes/origin/main", "HEAD~1"]);
        git(d, &["branch", "--set-upstream-to=origin/main", "main"]);

        let out = git(d, &["status", "--porcelain", "--branch"]);
        let git_header = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap()
            .to_string();
        assert_eq!(gix_status(d).unwrap()[0], git_header);
        assert!(git_header.contains("[ahead 1]"), "sanity: {git_header}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod gix_show_view {
    use super::*;
    #[test]
    fn show_matches_git_for_header_and_diff() {
        let dir = TestGitRepo::with_author("gixshow", "Tester", "t@t");
        let d = dir.str_path();
        let git = |args: &[&str]| dir.git(args);
        std::fs::write(dir.join("f.txt"), "a\nb\nc\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "first"]);
        std::fs::write(dir.join("f.txt"), "a\nB\nc\n").unwrap();
        std::fs::write(dir.join("n.txt"), "new\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "second commit"]);

        let show = gix_show(d, "HEAD").unwrap();
        // Header: commit line, author, the subject (indented), and the diff.
        assert!(show.starts_with("commit "), "starts with commit <sha>");
        assert!(show.contains("Author: Tester <t@t>"));
        assert!(show.contains("    second commit"), "indented subject");
        assert!(
            show.contains("diff --git a/f.txt b/f.txt"),
            "modification diff"
        );
        assert!(show.contains("-b\n+B\n"), "the b→B change");
        assert!(show.contains("new file mode"), "n.txt addition vs parent");

        // The diff portion applies cleanly in reverse to a checkout of HEAD,
        // proving it really describes HEAD vs its parent.
        let start = show.find("diff --git").unwrap();
        let patch = dir.join("show.patch");
        std::fs::write(&patch, &show[start..]).unwrap();
        let ok = git(&["apply", "--check", "--reverse", patch.to_str().unwrap()])
            .status
            .success();
        assert!(ok, "show's diff is a valid patch against the worktree");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod gix_diff_apply {
    use super::*;

    // The decisive gate: gix-generated diffs must round-trip through
    // `git apply --cached` (magit reuses the same text to stage hunks). Covers
    // multi-hunk modify, deletion, and the no-trailing-newline footgun.
    #[test]
    fn unstaged_diff_round_trips_through_git_apply() {
        let dir = std::env::temp_dir().join(format!("macros-gixdiff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap()
        };
        let runq = |args: &[&str]| {
            let o = git(args);
            (
                o.status.success(),
                String::from_utf8_lossy(&o.stdout).into_owned(),
            )
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        // 8-line file (room for two separated hunks), a file to delete, and a
        // file with NO trailing newline at EOF.
        std::fs::write(dir.join("f.txt"), "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n").unwrap();
        std::fs::write(dir.join("g.txt"), "g1\ng2\n").unwrap();
        std::fs::write(dir.join("h.txt"), b"no-newline-eof").unwrap(); // no \n
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);

        // Working-tree edits: two far-apart hunks in f, delete g, change h (still
        // no trailing newline → exercises the `\ No newline` marker on both sides).
        std::fs::write(
            dir.join("f.txt"),
            "l1\nCHANGED2\nl3\nl4\nl5\nl6\nCHANGED7\nl8\n",
        )
        .unwrap();
        std::fs::remove_file(dir.join("g.txt")).unwrap();
        std::fs::write(dir.join("h.txt"), b"changed-no-newline").unwrap(); // no \n

        let diff = gix_diff_text(d, false).unwrap();
        assert!(diff.contains("diff --git a/f.txt b/f.txt"));
        assert!(diff.contains("deleted file mode"), "g.txt deletion present");
        assert!(
            diff.contains("\\ No newline at end of file"),
            "no-newline marker emitted for h.txt"
        );

        // Apply the whole diff to the index. Must succeed.
        let patch = dir.join("gix.patch");
        std::fs::write(&patch, &diff).unwrap();
        let (ok, _) = runq(&["apply", "--cached", patch.to_str().unwrap()]);
        assert!(ok, "git apply --cached accepted the gix diff");

        // Everything moved to the index: nothing left unstaged, all three staged.
        let (_, unstaged) = runq(&["diff", "--name-only"]);
        assert_eq!(
            unstaged.trim(),
            "",
            "no unstaged changes remain after apply"
        );
        let (_, staged) = runq(&["diff", "--cached", "--name-only"]);
        for f in ["f.txt", "g.txt", "h.txt"] {
            assert!(staged.contains(f), "{f} is staged after apply");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // Binary files must emit `Binary files … differ` with no body — never the
    // raw bytes (which garble magit's buffer and break its diff parsing).
    #[test]
    fn binary_files_emit_marker_not_content() {
        let dir = std::env::temp_dir().join(format!("macros-gixbin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        // A binary blob (embedded NUL), a text file, and a nested file whose
        // parent directory we'll delete (so the head tree has a tree entry).
        std::fs::write(dir.join("logo.bin"), [0u8, 1, 2, 0, 3, 255, 0, 4]).unwrap();
        std::fs::write(dir.join("t.txt"), "hello\n").unwrap();
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        std::fs::write(dir.join("pkg/a.txt"), "1\n").unwrap();
        std::fs::write(dir.join("pkg/b.txt"), "2\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        // Change the binary, add a new binary, and delete a whole directory.
        std::fs::write(dir.join("logo.bin"), [0u8, 9, 9, 9, 0, 1]).unwrap(); // unstaged binary change
        std::fs::write(dir.join("new.bin"), [1u8, 0, 2, 0, 3]).unwrap();
        git(&["add", "new.bin"]); // staged binary add
        git(&["rm", "-rq", "pkg"]); // staged delete of a directory's files

        let unstaged = gix_diff_text(d, false).unwrap();
        assert!(
            unstaged.contains("Binary files a/logo.bin and b/logo.bin differ"),
            "binary modification → marker, got:\n{unstaged}"
        );
        // No raw binary leaked as +/- content, and no spurious newline marker.
        assert!(!unstaged.contains("\\ No newline at end of file"));
        assert!(!unstaged.contains('\u{0}'), "no NUL bytes in the diff text");

        let staged = gix_diff_text(d, true).unwrap();
        assert!(
            staged.contains("Binary files /dev/null and b/new.bin differ"),
            "binary addition → marker, got:\n{staged}"
        );
        assert!(
            !staged.contains('\u{0}'),
            "no tree-object bytes leaked into staged diff"
        );
        // The directory delete shows its two files individually, never a `pkg` tree.
        assert!(staged.contains("a/pkg/a.txt") && staged.contains("a/pkg/b.txt"));
        assert!(
            !staged.lines().any(|l| l == "diff --git a/pkg b/pkg"),
            "no bare-directory diff entry"
        );
        // The diff stays parseable: exactly one `diff --git` per changed file.
        assert_eq!(
            unstaged.matches("diff --git").count(),
            1,
            "one file in unstaged"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // Staged diff (HEAD↔index) must describe the staged delta exactly: it
    // reverse-applies cleanly to the index, unstaging the change.
    #[test]
    fn cached_diff_matches_staged_delta() {
        let dir = std::env::temp_dir().join(format!("macros-gixdiffc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("f.txt"), "a\nb\nc\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);

        // Stage a modification and a brand-new file.
        std::fs::write(dir.join("f.txt"), "a\nB\nc\n").unwrap();
        std::fs::write(dir.join("n.txt"), "new\nfile\n").unwrap();
        git(&["add", "-A"]);

        let cached = gix_diff_text(d, true).unwrap();
        assert!(cached.contains("--- a/f.txt"), "modification present");
        assert!(cached.contains("new file mode"), "n.txt addition present");

        // Reverse-applying the staged diff to the index unstages it cleanly.
        let patch = dir.join("cached.patch");
        std::fs::write(&patch, &cached).unwrap();
        let ok = git(&["apply", "--cached", "--reverse", patch.to_str().unwrap()])
            .status
            .success();
        assert!(ok, "staged diff reverse-applies to the index");
        let after = git(&["diff", "--cached", "--name-only"]).stdout;
        assert_eq!(
            String::from_utf8_lossy(&after).trim(),
            "",
            "index back to HEAD after reverse-apply"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod magit_blame_gix {
    use super::*;
    // magit's inline blame prefers gix and falls back to `git blame` only when
    // gix can't keep annotations aligned (a modified working-tree file).
    #[test]
    fn blame_prefers_gix_falls_back_to_git_when_dirty() {
        let dir = TestGitRepo::new("blame-gix");
        let d = dir.str_path();
        let git = |args: &[&str]| {
            dir.git(args);
        };
        std::fs::write(dir.join("f.txt"), "a\nb\nc\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-qm", "init"]);

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

        // Clean file → gix path: one record per line, attributed to a real commit.
        assert_eq!(
            v(&format!(r#"(length (magit-blame-fetch {d:?} "f.txt"))"#)),
            "3"
        );
        assert_eq!(
            v(&format!(
                r#"(magit-blame-uncommitted? (car (magit-blame-fetch {d:?} "f.txt")))"#
            )),
            "#f",
            "clean file blamed via gix → committed sha, not 0000000"
        );

        // Modify line 2 on disk (uncommitted): gix bails on the mismatch, so the
        // fetch falls back to `git blame`, which marks the line not-yet-committed.
        std::fs::write(dir.join("f.txt"), "a\nCHANGED\nc\n").unwrap();
        assert_eq!(
            v(&format!(
                r#"(magit-blame-uncommitted? (list-ref (magit-blame-fetch {d:?} "f.txt") 1))"#
            )),
            "#t",
            "modified line → git fallback flags it 0000000"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod magit_panel_display {
    use super::*;
    use crate::settings::OptionValue;

    fn init_repo(tag: &str) -> TestGitRepo {
        let repo = TestGitRepo::new(tag);
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "-qm", "init"]);
        repo
    }

    #[test]
    fn default_split_right_focuses_existing_and_restores_on_quit() {
        let repo = init_repo("panel-default");
        let d = repo.str_path();

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");

        // Single pane showing a source file: default `magit-display-mode`
        // ("split-right") splits right, selects the new pane, renders *magit*,
        // and skips scrolling with the old buffer's row.
        engine.set_snapshot(EditorSnapshot {
            name: "a.txt".into(),
            windows: vec![0],
            window_buffers: vec![(0, "a.txt".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        let split_pos = cmds
            .iter()
            .position(|c| matches!(c, EditorCommand::SplitWindowRight))
            .expect("default magit-display-mode splits right");
        let other_pos = cmds
            .iter()
            .position(|c| matches!(c, EditorCommand::OtherWindow))
            .expect("switches into the fresh split");
        let render_pos = cmds
            .iter()
            .position(|c| {
                matches!(c, EditorCommand::RenderBuffer { name, quiet: false, .. } if name == "*magit*")
            })
            .expect("renders *magit*");
        assert!(split_pos < other_pos && other_pos < render_pos);
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::ScrollCursorToRow(_))),
            "opening *magit* from another buffer must not apply the old buffer's row"
        );
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#t")
        );

        // Now *magit* is visible in pane 1 while the user is focused on pane 0:
        // calling `magit-status-in` again selects pane 1 without splitting, and
        // preserves *magit-created-window*.
        engine.set_snapshot(EditorSnapshot {
            name: "a.txt".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "a.txt".into()), (1, "*magit*".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        assert!(
            !cmds.iter().any(|c| matches!(
                c,
                EditorCommand::SplitWindowRight | EditorCommand::SplitWindowBelow
            )),
            "must not split again when *magit* is already visible"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::SelectWindow(1))),
            "focuses the existing *magit* panel"
        );
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#t")
        );

        // When *magit* is already focused in pane 1, refreshing keeps scroll
        // pinned and emits neither split nor select-window.
        engine.set_snapshot(EditorSnapshot {
            name: "*magit*".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "a.txt".into()), (1, "*magit*".into())],
            selected_window: 1,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        assert!(
            !cmds.iter().any(|c| matches!(
                c,
                EditorCommand::SplitWindowRight
                    | EditorCommand::SplitWindowBelow
                    | EditorCommand::SelectWindow(_)
            )),
            "no window churn when *magit* is already focused"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::ScrollCursorToRow(_))),
            "refreshing focused *magit* pins cursor row"
        );

        // Quitting *magit* when Magit created the split panel and another panel
        // remains closes the panel via kill-buffer-and-window.
        let cmds = engine.eval("(magit-quit)").unwrap().commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::KillBufferAndWindow)),
            "magit-quit closes the split panel it created: {cmds:?}"
        );
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#f")
        );

        // If Magit created a panel but it later became the sole window (e.g. C-x 1),
        // magit-quit falls back to plain kill-buffer so delete-window doesn't complain.
        engine.eval("(set-magit-created-window! #t)").unwrap();
        engine.set_snapshot(EditorSnapshot {
            name: "*magit*".into(),
            windows: vec![1],
            window_buffers: vec![(1, "*magit*".into())],
            selected_window: 1,
            ..Default::default()
        });
        let cmds = engine.eval("(magit-quit)").unwrap().commands;
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::KillBuffer)));
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::KillBufferAndWindow)),
            "sole window must use kill-buffer, not kill-buffer-and-window"
        );
    }

    #[test]
    fn display_mode_options_and_sidebar_guard() {
        let repo = init_repo("panel-modes");
        let d = repo.str_path();

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");

        // "same-window": opens over current buffer, no split, quit uses kill-buffer.
        engine.set_options(std::collections::HashMap::from([(
            "magit-display-mode".into(),
            OptionValue::Str("same-window".into()),
        )]));
        engine.set_snapshot(EditorSnapshot {
            name: "a.txt".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "a.txt".into()), (1, "b.txt".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        assert!(!cmds.iter().any(|c| matches!(
            c,
            EditorCommand::SplitWindowRight
                | EditorCommand::SplitWindowBelow
                | EditorCommand::OtherWindow
        )));
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#f")
        );
        let qcmds = engine.eval("(magit-quit)").unwrap().commands;
        assert!(qcmds.iter().any(|c| matches!(c, EditorCommand::KillBuffer)));
        assert!(
            !qcmds
                .iter()
                .any(|c| matches!(c, EditorCommand::KillBufferAndWindow))
        );

        // "split-below": splits vertically.
        engine.set_options(std::collections::HashMap::from([(
            "magit-display-mode".into(),
            OptionValue::Str("split-below".into()),
        )]));
        engine.set_snapshot(EditorSnapshot {
            name: "a.txt".into(),
            windows: vec![0],
            window_buffers: vec![(0, "a.txt".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowBelow))
        );
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::OtherWindow)));
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#t")
        );

        // "other-window" with 2 panes: reuses the other pane without splitting.
        engine.set_options(std::collections::HashMap::from([(
            "magit-display-mode".into(),
            OptionValue::Str("other-window".into()),
        )]));
        engine.set_snapshot(EditorSnapshot {
            name: "a.txt".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "a.txt".into()), (1, "b.txt".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        assert!(!cmds.iter().any(|c| matches!(
            c,
            EditorCommand::SplitWindowRight | EditorCommand::SplitWindowBelow
        )));
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::OtherWindow)));
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#f")
        );

        // "other-window" with 1 pane: splits right and marks created-window.
        engine.set_snapshot(EditorSnapshot {
            name: "a.txt".into(),
            windows: vec![0],
            window_buffers: vec![(0, "a.txt".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowRight))
        );
        assert_eq!(
            engine
                .eval("(magit-created-window?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#t")
        );

        // Launching from `*dired-sidebar*` with another pane leaves the narrow
        // sidebar first before splitting right.
        engine.set_options(std::collections::HashMap::from([(
            "magit-display-mode".into(),
            OptionValue::Str("split-right".into()),
        )]));
        engine.set_snapshot(EditorSnapshot {
            name: "*dired-sidebar*".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "*dired-sidebar*".into()), (1, "a.txt".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine
            .eval(&format!("(magit-status-in {d:?})"))
            .unwrap()
            .commands;
        let first_other = cmds
            .iter()
            .position(|c| matches!(c, EditorCommand::OtherWindow))
            .expect("moves off sidebar");
        let split_pos = cmds
            .iter()
            .position(|c| matches!(c, EditorCommand::SplitWindowRight))
            .expect("splits the main pane");
        assert!(first_other < split_pos);
    }

    #[test]
    fn visit_file_reuses_visible_or_sibling_panel_before_splitting() {
        let repo = init_repo("panel-visit");
        let d = repo.str_path();
        let file_path = repo.join("a.txt").to_string_lossy().into_owned();

        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "magit");
        engine.eval(&format!("(set! *magit-dir* {d:?})")).unwrap();
        engine
            .eval(r#"(set! *magit-sections* (list (list 0 "a.txt" "unstaged" 1 1)))"#)
            .unwrap();

        // 1. Target file is already shown in pane 0: select pane 0 directly.
        engine.set_buffer_names(vec!["a.txt".into(), "*magit*".into()]);
        engine.set_buffer_paths(std::collections::HashMap::from([(
            "a.txt".into(),
            file_path.clone(),
        )]));
        engine.set_snapshot(EditorSnapshot {
            name: "*magit*".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "a.txt".into()), (1, "*magit*".into())],
            selected_window: 1,
            ..Default::default()
        });
        let cmds = engine.eval("(magit-visit-file)").unwrap().commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::SelectWindow(0)))
        );
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowRight))
        );

        // 2. Sibling pane exists showing a different buffer: switch to it via
        //    other-window and open the file there without spawning a 3rd split.
        engine.set_buffer_names(vec!["other.txt".into(), "*magit*".into()]);
        engine.set_buffer_paths(std::collections::HashMap::new());
        engine.set_snapshot(EditorSnapshot {
            name: "*magit*".into(),
            windows: vec![0, 1],
            window_buffers: vec![(0, "other.txt".into()), (1, "*magit*".into())],
            selected_window: 1,
            ..Default::default()
        });
        let cmds = engine.eval("(magit-visit-file)").unwrap().commands;
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::OtherWindow)));
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::OpenFile(_))));
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowRight))
        );

        // 3. Sole window: split right and open the file in the new pane.
        engine.set_buffer_names(vec!["*magit*".into()]);
        engine.set_snapshot(EditorSnapshot {
            name: "*magit*".into(),
            windows: vec![0],
            window_buffers: vec![(0, "*magit*".into())],
            selected_window: 0,
            ..Default::default()
        });
        let cmds = engine.eval("(magit-visit-file)").unwrap().commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowRight))
        );
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::OtherWindow)));
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::OpenFile(_))));
    }
}
