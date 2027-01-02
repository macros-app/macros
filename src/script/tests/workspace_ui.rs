use futures::channel::mpsc::UnboundedReceiver;

use super::helpers::{TempDir, fresh_persistence_dir, load_with_deps};
use super::*;

/// Every embedded startup script loads, in real startup order, through one
/// engine — catches cross-file identifier/ordering bugs and missing bridges.
#[test]
fn all_startup_scripts_load() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    // Every user-facing entry point is M-x discoverable (registered for the
    // helm-execute-command list). Guards against a lib forgetting to register.
    for cmd in [
        "magit-status",
        "magit",
        "dired",
        "shell",
        "compile",
        "occur",
        "comment-dwim",
        "replace-string",
        "helm-buffers",
        "helm-find-files",
        "helm-magit",
        "projectile-find-file",
        "projectile-grep",
        "projectile-switch-project",
        "sort-lines",
        "goto-line-cmd",
        "fill-paragraph",
        "set-fill-column",
        "licenses",
        "skim",
        "skim-browse-url",
        "feeds",
        "feeds-update",
    ] {
        let q = format!(r#"(if (member "{cmd}" *interactive-commands*) "y" "n")"#);
        assert_eq!(
            engine.eval(&q).unwrap().value.as_deref(),
            Some("\"y\""),
            "{cmd} is not registered for M-x"
        );
    }
}

/// The bundled skim browser parses, styles and lays out a page with no
/// network and no editor behind it: HTML → DOM, `<style>` through the
/// cascade (`display:none`), then block/list/table layout into text lines
/// with the page's links collected.
#[test]
fn skim_lays_out_a_page() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let out = engine
        .eval(
            r##"
(let* ((html (string-append
           "<html><head><title>T</title><style>.gone{display:none}</style></head><body>"
           "<h1>Hello</h1><p>One <b>two</b> <a href='/next'>three</a></p>"
           "<p class='gone'>hidden</p>"
           "<ul><li>alpha<li>beta</ul>"
           "<table border=1><tr><th>k</th><th>v</th></tr><tr><td>x</td><td>42</td></tr></table>"
           "</body></html>"))
   (parsed (skim--parse-html html))
   (sheet (foldl (lambda (css sh) (skim--parse-css sh css 1 #t))
                 (skim--ua-sheet) (cadr parsed)))
   (L (skim--layout (car parsed) sheet "https://example.com/" 60 (hash)))
   (text (apply string-append
                (map (lambda (l) (string-append (skim--line-text l) "\n"))
                     (hash-try-get L 'lines)))))
  (string-append (number->string (vector-length (hash-try-get L 'links))) "|" text))
"##,
        )
        .expect("skim layout failed")
        .value
        .unwrap();
    let (links, text) = out.trim_matches('"').split_once('|').unwrap();
    assert_eq!(links, "1", "{text}");
    for want in ["Hello", "One two three", "alpha", "beta", "42"] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    assert!(
        !text.contains("hidden"),
        "display:none text was laid out:\n{text}"
    );
    // The bordered table is box-drawn, with both cells on one row.
    assert!(
        // The value is a printed string, so line breaks arrive escaped.
        text.split("\\n")
            .any(|l| l.contains('x') && l.contains("42") && l.contains('│') && !l.contains('k')),
        "{text}"
    );
}

/// The bundled feed reader parses RSS and Atom, reads the `"feeds"` option
/// format, and applies elfeed-style filters, with no network or editor.
#[test]
fn feeds_parses_rss_and_atom_and_filters() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let v = |q: &str| {
        engine
            .eval(q)
            .unwrap_or_else(|e| panic!("{q}: {e}"))
            .value
            .unwrap()
    };
    let titles = |xml: &str| {
        v(&format!(
            r##"(let ((p (ef--parse-feed "{xml}")))
                  (string-append (car p) "|"
                    (apply string-append
                      (map (lambda (e) (string-append (hash-try-get e 'title) "@"
                                                      (hash-try-get e 'link) ";"))
                           (cdr p)))))"##
        ))
    };
    assert_eq!(
        titles(
            "<rss><channel><title>Chan</title>\
             <item><title>One &amp; two</title><link>https://e.com/1</link>\
             <pubDate>Mon, 02 Nov 2026 10:00:00 GMT</pubDate></item>\
             <item><title><![CDATA[Three]]></title><link>https://e.com/3</link></item>\
             </channel></rss>"
        ),
        r#""Chan|One & two@https://e.com/1;Three@https://e.com/3;""#
    );
    assert_eq!(
        titles(
            "<feed><title>Atom</title><entry><title>A</title>\
             <link href='https://e.com/a'/><id>urn:a</id>\
             <updated>2026-11-02T10:00:00Z</updated></entry></feed>"
        ),
        r#""Atom|A@https://e.com/a;""#
    );
    // CDATA `<item>` inside a description must not split the feed or drop content,
    // CDATA literal `<World>` in a title must be preserved, and Atom rel="alternate"
    // must win even when `href` precedes `rel` after another `<link>`.
    assert_eq!(
        v(
            r##"(let* ((xml "<rss><channel><title>Feed</title><item><title><![CDATA[Hello <World> & Friends]]></title><link>https://e.com/1</link><description><![CDATA[<p>Use <item> safely</p>]]></description></item></channel></rss>")
                     (p (ef--parse-feed xml))
                     (es (cdr p))
                     (e (car es)))
                (list (length es) (hash-try-get e 'title) (hash-try-get e 'content)))"##
        ),
        r#"(1 "Hello <World> & Friends" "<p>Use <item> safely</p>")"#
    );
    assert_eq!(
        v(
            r##"(let* ((xml "<feed><title>Atom</title><entry><title>Post</title><link rel='replies' href='https://e.com/comments'/><link href='https://e.com/post' rel='alternate'/><id>urn:p</id></entry></feed>")
                     (e (car (cdr (ef--parse-feed xml)))))
                (hash-try-get e 'link))"##
        ),
        r#""https://e.com/post""#
    );
    // "url|tag,tag url" → ((url tag tag) (url)).
    assert_eq!(
        v(r#"(ef--parse-feeds-option "https://a/rss|dev,news   https://b/atom")"#),
        r#"(("https://a/rss" "dev" "news") ("https://b/atom"))"#
    );
    // A filter is a conjunction: +tag must be present, -tag absent.
    let visible = |tags: &str, flt: &str| {
        v(&format!(
            r#"(if (ef--entry-visible?
                     (hash 'title "Rust 2.0" 'feed-title "Blog" 'tags '({tags}) 'date 0)
                     (ef--parse-filter "{flt}"))
                   "y" "n")"#
        ))
    };
    assert_eq!(visible(r#""unread" "dev""#, "+unread +dev rust"), "\"y\"");
    assert_eq!(visible(r#""dev""#, "+unread"), "\"n\"");
    assert_eq!(visible(r#""unread" "dev""#, "-dev"), "\"n\"");
    assert_eq!(visible(r#""unread""#, "!rust"), "\"n\"");
}

/// END-TO-END over the real startup load: switching perspectives (as the
/// title-bar dropdown does, via perspective-open) repoints BOTH consumers —
/// core.scm's `project-directory` (compile, term) and magit.scm's
/// `magit-current-repo` (`C-x g`). This must run through the actual
/// cross-file wiring: perspectives.scm cannot install the hooks with a raw
/// top-level `set!` (a later file's top-level set! doesn't mutate the
/// binding an earlier file's functions read — Steel resolves free
/// identifiers at definition time); it must call the owner files' setter
/// functions, whose internal set! mutates the binding the owners read.
#[test]
fn perspective_switch_repoints_project_directory_and_magit() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
    // This repo is a real project + git work-tree — a root the hooks can
    // resolve without any editor/buffer state behind the snapshot.
    let root = env!("CARGO_MANIFEST_DIR");
    engine
        .eval(&format!(
            r#"(perspective-update "{root}" "{root}/Cargo.toml")"#
        ))
        .unwrap();
    engine
        .eval(&format!(r#"(perspective-open "{root}")"#))
        .unwrap();
    // No file-visiting buffer exists (empty snapshot), so both results can
    // only come from the perspective hooks — the buffer fallbacks yield #f.
    assert_eq!(
        v("(project-directory)"),
        format!("\"{root}\""),
        "compile/term should target the selected perspective"
    );
    assert_eq!(
        v("(magit-current-repo)"),
        format!("\"{root}\""),
        "magit should target the selected perspective"
    );
}

#[test]
fn term_in_directory_overrides_perspective_while_term_follows_project_directory() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let root = env!("CARGO_MANIFEST_DIR");
    engine
        .eval(&format!(
            r#"(perspective-update "{root}" "{root}/Cargo.toml")"#
        ))
        .unwrap();
    engine
        .eval(&format!(r#"(perspective-open "{root}")"#))
        .unwrap();
    engine.set_snapshot(EditorSnapshot {
        name: "notes.txt".into(),
        directory: "/tmp/other-dir".into(),
        ..EditorSnapshot::default()
    });

    // Title-bar "+" uses `term-in-directory` with `$HOME`, ignoring any sticky
    // perspective or active buffer directory.
    let home = "/tmp/macros-test-home";
    let out = engine
        .eval(&format!(r#"(term-in-directory "{home}")"#))
        .unwrap();
    assert!(
        out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::MakeTerminal(a) if a.name.is_empty() && a.directory == home
        )),
        "term-in-directory should spawn in explicit directory: {:?}",
        out.commands
    );

    // `(term)` (used by buffer header split right/down) falls back to
    // `(project-directory)` -> active perspective when the active tab group
    // has no directory of its own (`tab_group_directory` is empty).
    let out = engine.eval("(term)").unwrap();
    assert!(
        out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::MakeTerminal(a) if a.name.is_empty() && a.directory == root
        )),
        "term should fall back to active perspective when tab group has no dir: {:?}",
        out.commands
    );

    // When the active tab group has a live terminal CWD, `(term)` and
    // `(term-open)` use that exact CWD over the global sticky perspective.
    let tg_term_dir = format!("{root}/crates/rustty");
    engine.set_snapshot(EditorSnapshot {
        name: "zsh".into(),
        directory: tg_term_dir.clone(),
        tab_group_directory: tg_term_dir.clone(),
        tab_group_directory_is_terminal: true,
        ..EditorSnapshot::default()
    });
    let out = engine.eval("(term)").unwrap();
    assert!(
        out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::MakeTerminal(a) if a.name.is_empty() && a.directory == tg_term_dir
        )),
        "term should preserve active tab group's terminal CWD over sticky perspective: {:?}",
        out.commands
    );

    // When the active tab group's directory comes from a file inside a project,
    // `(term)` resolves to that file's enclosing project root.
    let tg_file_dir = format!("{root}/src/editor");
    engine.set_snapshot(EditorSnapshot {
        name: "panes.rs".into(),
        directory: tg_file_dir.clone(),
        tab_group_directory: tg_file_dir,
        tab_group_directory_is_terminal: false,
        ..EditorSnapshot::default()
    });
    let out = engine.eval("(term)").unwrap();
    assert!(
        out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::MakeTerminal(a) if a.name.is_empty() && a.directory == root
        )),
        "term should resolve file tab-group dir to project root: {:?}",
        out.commands
    );

    // `(term-open-in-directory program dir)` ignores both sticky perspective
    // and active tab-group directory so `+` hold-click agents start in `$HOME`.
    let out = engine
        .eval(&format!(r#"(term-open-in-directory "claude" "{home}")"#))
        .unwrap();
    assert!(
        out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::MakeTerminal(a)
                if a.name.is_empty() && a.program == "claude" && a.directory == home
        )),
        "term-open-in-directory should spawn program in explicit directory: {:?}",
        out.commands
    );
}

#[test]
fn terminal_magit_repo_detection_for_local_terminal_and_files() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // Real git repo root (`CARGO_MANIFEST_DIR`) and a subdirectory inside it.
    let repo_root = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let repo_sub = format!("{repo_root}/src");
    let non_repo =
        std::env::temp_dir().join(format!("macros-non-repo-magit-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&non_repo);
    let non_repo_s = non_repo.to_string_lossy().into_owned();

    // 1. Local terminal in a git subdirectory resolves to the repo root (even
    //    with no visited file and no active perspective).
    engine.set_snapshot(EditorSnapshot {
        name: "*terminal*".into(),
        major_mode: "term".into(),
        directory: repo_sub.clone(),
        ..Default::default()
    });
    let resolved = v("(magit-current-repo)");
    let resolved_path = std::fs::canonicalize(resolved.trim_matches('"')).unwrap();
    assert_eq!(
        resolved_path,
        std::path::PathBuf::from(&repo_root),
        "local terminal inside a git subdirectory should resolve its repo root"
    );

    // 2. Local terminal outside any git repo resolves to #f even when an
    //    earlier perspective pointed to another repo.
    engine
        .eval(&format!(
            r#"(perspective-update "{repo_root}" "{repo_root}/Cargo.toml")"#
        ))
        .unwrap();
    engine
        .eval(&format!(r#"(perspective-open "{repo_root}")"#))
        .unwrap();
    engine.set_snapshot(EditorSnapshot {
        name: "*terminal*".into(),
        major_mode: "term".into(),
        directory: non_repo_s.clone(),
        ..Default::default()
    });
    assert_eq!(
        v("(magit-current-repo)"),
        "#f",
        "terminal outside any git repo should not open an unrelated perspective's repo"
    );

    // 3. Regular text file inside a git repo continues to resolve as before.
    engine.set_snapshot(EditorSnapshot {
        name: "main.rs".into(),
        major_mode: "rust".into(),
        directory: repo_sub,
        path: format!("{repo_root}/src/main.rs"),
        ..Default::default()
    });
    let resolved_file = v("(magit-current-repo)");
    assert_eq!(
        std::fs::canonicalize(resolved_file.trim_matches('"')).unwrap(),
        std::path::PathBuf::from(&repo_root)
    );

    // 4. Remote multiplexed terminal dispatches MultiplexerOpenMagit to that host.
    let mut mux_snap = crate::script::MultiplexerUiSnapshot::default();
    mux_snap
        .remote_buffers
        .push(crate::script::MultiplexerRemoteBufferSnap {
            alias: "box".into(),
            full_name: "box:*terminal*".into(),
            remote_name: "*terminal*".into(),
            kind: "term".into(),
            modified: false,
            read_only: false,
            buf_id: 7,
        });
    engine.set_multiplexer_ui_snapshot(mux_snap);
    engine.set_snapshot(EditorSnapshot {
        name: "box:*terminal*".into(),
        major_mode: "term".into(),
        directory: non_repo_s,
        ..Default::default()
    });
    let res = engine.eval("(magit-status)").unwrap();
    assert!(
        res.commands.iter().any(|c| matches!(
            c,
            EditorCommand::Multiplexer(MultiplexerCmd::OpenMagit { alias, .. }) if alias == "box"
        )),
        "expected MultiplexerOpenMagit for remote terminal, got {:?}",
        res.commands
    );

    let _ = std::fs::remove_dir_all(&non_repo);
}

/// PRODUCTION-FAITHFUL repro of "first compile after a title-bar switch runs
/// in the old project": every step goes through the editor's real dispatch
/// (`call_action` = Task::Call, exactly what dropdown clicks, hooks, and
/// minibuffer callbacks use — NOT Task::Eval), with the snapshot updated the
/// way the editor publishes it around each step. Two real on-disk projects;
/// switch A→B via the dropdown's `perspective-select`, simulate the resume
/// file opening (snapshot → B, find-file-hook), then run compile ONCE — it
/// must cd into B immediately, not on the second try.
///
/// Flat harness with a stubbed persistence-dir, NOT the full startup set:
/// perspective-track calls perspective-save, and under the real startup
/// scripts that writes to the developer's live ~/.config/macros/perspectives.
/// The per-file eval structure (the binding semantics under test) is the
/// same either way.
#[test]
fn dropdown_switch_then_first_compile_uses_new_project() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/diagnostics.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/lib-async.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/helm.scm"))
        .unwrap();
    engine
        .eval(&format!(
            r#"
            (define (persistence-dir) "{}")
            (define *magit-scope-hook* #f)
            (define (set-magit-scope-hook! f) (set! *magit-scope-hook* f))
            "#,
            fresh_persistence_dir()
        ))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/perspectives.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/shell.scm"))
        .unwrap();
    // Two throwaway projects with distinct basenames (so dropdown labels are
    // their basenames) and a marker file each.
    let base = TempDir::new("persp-switch");
    let (proj_a, proj_b) = (base.join("alpha"), base.join("beta"));
    for p in [&proj_a, &proj_b] {
        std::fs::create_dir_all(p).unwrap();
        std::fs::write(p.join(".projectile"), "").unwrap();
        std::fs::write(p.join("main.txt"), "x\n").unwrap();
    }
    let (a, b) = (proj_a.to_str().unwrap(), proj_b.to_str().unwrap());
    let snap = |dir: &str, file: &str| {
        engine.set_snapshot(EditorSnapshot {
            name: "main.txt".to_string(),
            directory: dir.to_string(),
            path: file.to_string(),
            ..Default::default()
        });
    };
    // Work in A, then in B, then back in A — as find-file-hook would fire.
    snap(a, &format!("{a}/main.txt"));
    engine.call_action("perspective-track", None);
    snap(b, &format!("{b}/main.txt"));
    engine.call_action("perspective-track", None);
    snap(a, &format!("{a}/main.txt"));
    engine.call_action("perspective-track", None);
    // Title-bar switch to beta: the dropdown click's exact dispatch.
    engine.call_action("perspective-select", Some("beta"));
    // The editor processes the queued open-file: snapshot now describes B's
    // resume file and find-file-hook fires perspective-track.
    snap(b, &format!("{b}/main.txt"));
    engine.call_action("perspective-track", None);
    let compile_args = |engine: &ScriptEngine| -> Vec<String> {
        let cmds = engine.call_action("compile-run", Some("make"));
        cmds.iter()
            .find_map(|c| match c {
                EditorCommand::MakeProcess(p) => Some(p.args.clone()),
                _ => None,
            })
            .expect("compile should spawn a process")
    };
    // FIRST compile after the switch — regression: it ran in alpha.
    let args = compile_args(&engine);
    assert!(
        args.iter().any(|s| s.contains(b)) && args.iter().any(|s| s.contains("make")),
        "first compile after switch must run in beta, ran: {args:?}"
    );
    engine.call_action("compile-done", Some("0"));
    // An INCIDENTAL activation of an alpha buffer — killing *compilation*
    // activates the ring's survivor, pane dances re-select windows — fires
    // buffer-switch-hook (perspective-note). It must do resume bookkeeping
    // only, NOT re-point the current perspective: the user selected beta.
    // Regression: the next compile silently ran in alpha.
    snap(a, &format!("{a}/main.txt"));
    engine.call_action("perspective-note", None);
    assert_eq!(
        engine.eval("*perspective-current*").unwrap().value.unwrap(),
        format!("\"{b}\""),
        "incidental buffer activation must not switch the perspective"
    );
    let args = compile_args(&engine);
    assert!(
        args.iter().any(|s| s.contains(b)) && args.iter().any(|s| s.contains("make")),
        "second compile must still run in beta, ran: {args:?}"
    );
}

/// Deliberately switching to a file in another project (C-x b / cycling /
/// revisiting an open buffer / an LSP jump) fires `buffer-select-hook`,
/// which re-points the current perspective — the title bar and the project
/// commands that follow it move with the user. An INCIDENTAL activation of
/// the same file (pane-focus dance) fires only `buffer-switch-hook` and must
/// leave the perspective put. Same flat, stubbed-persistence harness as
/// `dropdown_switch_then_first_compile_uses_new_project`.
#[test]
fn deliberate_buffer_switch_follows_project_incidental_does_not() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/diagnostics.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/lib-async.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/helm.scm"))
        .unwrap();
    engine
        .eval(&format!(
            r#"
            (define (persistence-dir) "{}")
            (define *magit-scope-hook* #f)
            (define (set-magit-scope-hook! f) (set! *magit-scope-hook* f))
            "#,
            fresh_persistence_dir()
        ))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/perspectives.scm"))
        .unwrap();
    let base = TempDir::new("persp-follow");
    let (proj_a, proj_b) = (base.join("alpha"), base.join("beta"));
    for p in [&proj_a, &proj_b] {
        std::fs::create_dir_all(p).unwrap();
        std::fs::write(p.join(".projectile"), "").unwrap();
        std::fs::write(p.join("main.txt"), "x\n").unwrap();
    }
    let (a, b) = (proj_a.to_str().unwrap(), proj_b.to_str().unwrap());
    let snap = |dir: &str, file: &str| {
        engine.set_snapshot(EditorSnapshot {
            name: "main.txt".to_string(),
            directory: dir.to_string(),
            path: file.to_string(),
            ..Default::default()
        });
    };
    let current =
        |engine: &ScriptEngine| engine.eval("*perspective-current*").unwrap().value.unwrap();
    // Open alpha's file (fresh find-file): perspective becomes alpha.
    snap(a, &format!("{a}/main.txt"));
    engine.call_action("perspective-track", None);
    assert_eq!(current(&engine), format!("\"{a}\""));
    // Now the alpha and beta buffers are both open. Deliberately switch to
    // beta's already-open buffer (C-x b): buffer-select-hook fires and the
    // perspective must follow into beta.
    snap(b, &format!("{b}/main.txt"));
    engine.call_action("perspective-follow", None);
    assert_eq!(
        current(&engine),
        format!("\"{b}\""),
        "deliberate switch to a file in another project must re-point the perspective"
    );
    // An incidental pane-focus activation of alpha's buffer fires only
    // buffer-switch-hook (perspective-note) — the perspective stays beta.
    snap(a, &format!("{a}/main.txt"));
    engine.call_action("perspective-note", None);
    assert_eq!(
        current(&engine),
        format!("\"{b}\""),
        "incidental activation must not re-point the perspective"
    );
    // Switching within the same project must not thrash / re-render need not
    // change the current root.
    snap(b, &format!("{b}/main.txt"));
    engine.call_action("perspective-follow", None);
    assert_eq!(current(&engine), format!("\"{b}\""));
}

mod display_modes {
    use super::*;
    #[test]
    fn line_number_and_scroll_bar_modes() {
        let (engine, _rx) = ScriptEngine::new();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        assert_eq!(
            v(r#"(if (member "line-numbers-mode" (command-list)) "y" "n")"#),
            "\"y\""
        );
        assert_eq!(
            v(r#"(if (member "scroll-bar-mode" (command-list)) "y" "n")"#),
            "\"y\""
        );
        assert_eq!(
            v(r#"(if (member "word-wrap-mode" (command-list)) "y" "n")"#),
            "\"y\""
        );
        assert!(matches!(
            engine
                .eval("(line-numbers-mode)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::ToggleLineNumbers]
        ));
        assert!(matches!(
            engine
                .eval("(scroll-bar-mode)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::ToggleScrollBar]
        ));
        assert!(matches!(
            engine.eval("(mode-line-mode)").unwrap().commands.as_slice(),
            [EditorCommand::ToggleModeLine]
        ));
        assert!(matches!(
            engine
                .eval("(buffer-header-mode)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::ToggleBufferHeader]
        ));
        assert!(matches!(
            engine
                .eval("(toggle-mode-line-position)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::ToggleModeLinePosition]
        ));
        assert!(matches!(
            engine.eval("(word-wrap-mode)").unwrap().commands.as_slice(),
            [EditorCommand::ToggleWordWrap]
        ));
        assert_eq!(
            v(r#"(if (member "electric-pair-mode" (command-list)) "y" "n")"#),
            "\"y\""
        );
        assert!(matches!(
            engine
                .eval("(electric-pair-mode)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::ToggleElectricPair]
        ));
    }
}

mod window_targeting {
    use super::*;
    #[test]
    fn window_reads_and_commands() {
        let (engine, _rx) = ScriptEngine::new();
        engine.set_snapshot(EditorSnapshot {
            windows: vec![0, 2, 5],
            selected_window: 2,
            ..Default::default()
        });
        // read bridges over the snapshot
        assert_eq!(
            engine.eval("(selected-window)").unwrap().value.as_deref(),
            Some("2")
        );
        assert_eq!(
            engine.eval("(car (window-list))").unwrap().value.as_deref(),
            Some("0")
        );
        assert_eq!(
            engine
                .eval("(length (window-list))")
                .unwrap()
                .value
                .as_deref(),
            Some("3")
        );
        // command enqueues
        assert!(matches!(
            engine
                .eval("(select-window 5)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::SelectWindow(5)]
        ));
        assert!(
            matches!(engine.eval(r#"(open-file-other-window "/tmp/x.rs")"#).unwrap().commands.as_slice(),
            [EditorCommand::OpenFileOtherWindow(p)] if p == "/tmp/x.rs")
        );
    }

    #[test]
    fn get_buffer_window_finds_pane_or_minus_one() {
        let (engine, _rx) = ScriptEngine::new();
        engine.set_snapshot(EditorSnapshot {
            window_buffers: vec![(2, "main.rs".into()), (5, "*compilation*".into())],
            ..Default::default()
        });
        // A shown buffer reports its pane id; an unshown one reports -1.
        assert_eq!(
            engine
                .eval(r#"(get-buffer-window "*compilation*")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("5")
        );
        assert_eq!(
            engine
                .eval(r#"(get-buffer-window "main.rs")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            engine
                .eval(r#"(get-buffer-window "*scratch*")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("-1")
        );
    }
}

mod icons {
    use super::*;
    #[test]
    fn assets_load_and_set_line_icon() {
        // The AssetSource resolves a bundled Lucide icon.
        use gpui::AssetSource;
        let bytes = crate::assets::Assets.load("icons/folder.svg").unwrap();
        assert!(bytes.is_some(), "folder.svg should be bundled");
        assert!(
            crate::assets::Assets
                .load("icons/file-code.svg")
                .unwrap()
                .is_some()
        );
        // `add-line-icon` appends with an explicit tint face.
        let (engine2, _rx2) = ScriptEngine::new();
        assert!(matches!(
            engine2.eval(r#"(add-line-icon 1 2 "chevron-down" "comment")"#).unwrap().commands.as_slice(),
            [EditorCommand::AddLineIcon(1, 2, n, f)] if n == "chevron-down" && f == "comment"
        ));
        // The primitive enqueues a SetLineIcon with the parsed args.
        let (engine, _rx) = ScriptEngine::new();
        assert!(matches!(
            engine.eval(r#"(set-line-icon 3 4 "folder")"#).unwrap().commands.as_slice(),
            [EditorCommand::SetLineIcon(3, 4, n)] if n == "folder"
        ));
        assert!(matches!(
            engine
                .eval("(clear-line-icons)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::ClearLineIcons]
        ));
    }
}

mod perspectives_lib {
    use super::*;

    /// core + helm + a stubbed persistence-dir (a unique per-test sandbox, so
    /// perspective-load starts empty and nothing touches the real config —
    /// see `fresh_persistence_dir`), then perspectives.scm itself — the same
    /// sorted-order prefix the runtime uses.
    fn engine() -> (ScriptEngine, UnboundedReceiver<ScriptOutcome>) {
        let (engine, rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/helm.scm"))
            .unwrap();
        engine
            .eval(&format!(
                r#"(define (persistence-dir) "{}")"#,
                fresh_persistence_dir()
            ))
            .unwrap();
        // magit.scm declares these in production (it loads first); perspectives.scm
        // installs the hook via the setter so magit follows the title-bar project.
        engine
            .eval(
                r#"(define *magit-scope-hook* #f)
                   (define (set-magit-scope-hook! f) (set! *magit-scope-hook* f))"#,
            )
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/perspectives.scm"))
            .unwrap();
        (engine, rx)
    }

    /// First touch creates a perspective, a second touch of the same root only
    /// updates its resume file (order and length preserved).
    #[test]
    fn perspective_update_creates_then_refreshes() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(r#"(perspective-update "/w/proj" "/w/proj/a.rs")"#)
            .unwrap();
        engine
            .eval(r#"(perspective-update "/w/other" "/w/other/b.rs")"#)
            .unwrap();
        engine
            .eval(r#"(perspective-update "/w/proj" "/w/proj/c.rs")"#)
            .unwrap();
        assert_eq!(v("(length *perspectives*)"), "2");
        assert_eq!(v("(car (car *perspectives*))"), "\"/w/proj\"");
        assert_eq!(
            v(r#"(alist-ref *perspectives* "/w/proj")"#),
            "\"/w/proj/c.rs\""
        );
    }

    /// Labels are bare basenames until two roots collide, then both qualify
    /// with their parent directory; the reverse lookup honors the same rule.
    #[test]
    fn perspective_display_disambiguates_duplicates() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(r#"(perspective-update "/a/b/proj" "/a/b/proj/x.rs")"#)
            .unwrap();
        assert_eq!(v(r#"(perspective-display "/a/b/proj")"#), "\"proj\"");
        engine
            .eval(r#"(perspective-update "/z/other/proj" "/z/other/proj/y.rs")"#)
            .unwrap();
        assert_eq!(v(r#"(perspective-display "/a/b/proj")"#), "\"b/proj\"");
        assert_eq!(
            v(r#"(perspective-display "/z/other/proj")"#),
            "\"other/proj\""
        );
        assert_eq!(
            v(r#"(perspective-root-for-name "b/proj")"#),
            "\"/a/b/proj\""
        );
        assert_eq!(
            v(r#"(if (perspective-root-for-name "nope") "hit" "miss")"#),
            "\"miss\""
        );
    }

    /// One qualification level isn't always enough: /x/a/proj and /y/a/proj
    /// would both label "a/proj", the checkmark would mark both rows, and the
    /// label→root reverse lookup would open whichever registered first. Labels
    /// extend segment by segment until unique.
    #[test]
    fn perspective_display_qualifies_until_unique() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(r#"(perspective-update "/x/a/proj" "/x/a/proj/1.rs")"#)
            .unwrap();
        engine
            .eval(r#"(perspective-update "/y/a/proj" "/y/a/proj/2.rs")"#)
            .unwrap();
        assert_eq!(v(r#"(perspective-display "/x/a/proj")"#), "\"x/a/proj\"");
        assert_eq!(v(r#"(perspective-display "/y/a/proj")"#), "\"y/a/proj\"");
        assert_eq!(
            v(r#"(perspective-root-for-name "y/a/proj")"#),
            "\"/y/a/proj\""
        );
    }

    /// Selecting a perspective whose resume file vanished (but whose root
    /// still exists) falls back to a find-file Helm picker in that root
    /// instead of opening a dead path (after marking the picked perspective
    /// current).
    #[test]
    fn perspective_select_missing_file_falls_back_to_helm() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        let _base = TempDir::new("persp-missing");
        let root = _base.join("macros-persp-test-missing-file");
        std::fs::create_dir_all(&root).unwrap();
        engine
            .eval(&format!(
                r#"(perspective-update "{0}" "{0}/gone.rs")"#,
                root.display()
            ))
            .unwrap();
        match engine
            .eval(r#"(perspective-select "macros-persp-test-missing-file")"#)
            .unwrap()
            .commands
            .as_slice()
        {
            [EditorCommand::Helm(sources)] => {
                assert_eq!(sources.len(), 1);
            }
            other => panic!("expected Helm fallback, got {other:?}"),
        }
        assert_eq!(
            v("*perspective-current*"),
            format!("\"{}\"", root.display())
        );
    }

    /// Selecting a perspective whose ROOT vanished (project deleted or
    /// unmounted mid-session — startup only prunes at load) drops it from the
    /// list instead of switching to a dead project over an empty picker.
    #[test]
    fn perspective_select_vanished_root_removes_perspective() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(r#"(perspective-update "/nonexistent-macros-test/gone" "/nonexistent-macros-test/gone/a.rs")"#)
            .unwrap();
        engine
            .eval(r#"(set! *perspective-current* "/nonexistent-macros-test/gone")"#)
            .unwrap();
        let _ = engine.eval(r#"(perspective-select "gone")"#).unwrap();
        assert_eq!(v("(length *perspectives*)"), "0");
        assert_eq!(
            v(r#"(if *perspective-current* "set" "unset")"#),
            "\"unset\""
        );
    }

    /// The current perspective is sticky: entering a fileless buffer (dired,
    /// the sidebar, terminal, magit, *scratch*) or a file outside every
    /// project leaves the title bar on the project being worked in. Only
    /// visiting a file inside some project moves it. Regression: it used to
    /// clear to the neutral trigger on every sidebar or terminal visit.
    #[test]
    fn perspective_track_sticks_across_non_project_buffers() {
        let (engine, _rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/helm.scm"))
            .unwrap();
        // Stubs must precede perspectives.scm: Steel resolves free identifiers
        // at definition time, so later redefinitions wouldn't be seen.
        engine
            .eval(&format!(
                r#"
                (define (persistence-dir) "{}")
                (define *stub-root* "/w/proj")
                (define *stub-file* "/w/proj/a.rs")
                (define (project-root d) *stub-root*)
                (define (buffer-directory) "/w/proj")
                (define (buffer-file-name) *stub-file*)
                (define *magit-scope-hook* #f)
                (define (set-magit-scope-hook! f) (set! *magit-scope-hook* f))
                "#,
                fresh_persistence_dir()
            ))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/perspectives.scm"))
            .unwrap();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        // Visiting a project file makes its perspective current.
        engine.eval("(perspective-track)").unwrap();
        assert_eq!(v("*perspective-current*"), "\"/w/proj\"");
        // A fileless buffer (dired / sidebar / terminal) leaves it alone.
        engine.eval(r#"(set! *stub-file* "")"#).unwrap();
        engine.eval("(perspective-track)").unwrap();
        assert_eq!(v("*perspective-current*"), "\"/w/proj\"");
        // So does a file outside every project root.
        engine
            .eval(r#"(begin (set! *stub-root* #f) (set! *stub-file* "/elsewhere/x.txt"))"#)
            .unwrap();
        engine.eval("(perspective-track)").unwrap();
        assert_eq!(v("*perspective-current*"), "\"/w/proj\"");
    }

    /// perspectives.scm installs both scope hooks so project commands follow the
    /// title bar: *magit-scope-hook* (magit's git work-tree) and *project-dir-hook*
    /// (compile/term's project root). Each resolves the CURRENT perspective, and
    /// #f when none is active (so callers fall back to the current buffer).
    #[test]
    fn perspective_installs_scope_hooks() {
        let (engine, _rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/helm.scm"))
            .unwrap();
        // Stubs precede perspectives.scm so its hooks capture them (definition-
        // time resolution). gix-toplevel echoes its arg so the resolved root
        // flows through; the buffer/project stubs let perspective-track set one.
        // *magit-scope-hook* is stubbed because magit.scm isn't loaded here;
        // *project-dir-hook* comes from core.scm (loaded above).
        engine
            .eval(&format!(
                r#"
                (define (persistence-dir) "{}")
                (define (project-root d) "/w/proj")
                (define (buffer-directory) "/w/proj")
                (define (buffer-file-name) "/w/proj/a.rs")
                (define (gix-toplevel d) d)
                (define *magit-scope-hook* #f)
                (define (set-magit-scope-hook! f) (set! *magit-scope-hook* f))
                "#,
                fresh_persistence_dir()
            ))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/perspectives.scm"))
            .unwrap();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        // Both installed real thunks over the defaults.
        assert_eq!(
            v("(if (procedure? *magit-scope-hook*) \"y\" \"n\")"),
            "\"y\""
        );
        assert_eq!(
            v("(if (procedure? *project-dir-hook*) \"y\" \"n\")"),
            "\"y\""
        );
        // No perspective active yet → both #f (callers fall back to the buffer).
        assert_eq!(v(r#"(if (*magit-scope-hook*) "y" "n")"#), "\"n\"");
        assert_eq!(v(r#"(if (*project-dir-hook*) "y" "n")"#), "\"n\"");
        // After visiting a project file, both resolve that project's root.
        engine.eval("(perspective-track)").unwrap();
        assert_eq!(v("(*magit-scope-hook*)"), "\"/w/proj\"");
        assert_eq!(v("(*project-dir-hook*)"), "\"/w/proj\"");
    }

    /// Switching back to a perspective whose resume file is already open gets
    /// no find-file-hook (`open-file` only fires it on a fresh visit), so
    /// perspective-select must update `*perspective-current*` itself before
    /// opening the resume file.
    #[test]
    fn perspective_select_marks_current_before_opening() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        let _base = TempDir::new("persp-sync");
        let root = _base.join("macros-persp-test");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("resume.rs");
        std::fs::write(&file, "").unwrap();
        engine
            .eval(&format!(
                r#"(perspective-update "{}" "{}")"#,
                root.display(),
                file.display()
            ))
            .unwrap();
        engine
            .eval(r#"(perspective-update "/nonexistent-macros-test/other" "/nonexistent-macros-test/other/x.rs")"#)
            .unwrap();
        engine
            .eval(r#"(set! *perspective-current* "/nonexistent-macros-test/other")"#)
            .unwrap();
        match engine
            .eval(r#"(perspective-select "macros-persp-test")"#)
            .unwrap()
            .commands
            .as_slice()
        {
            [EditorCommand::OpenFile(path)] => {
                assert!(path.ends_with("resume.rs"), "path: {path}");
            }
            other => panic!("expected OpenFile, got {other:?}"),
        }
        assert_eq!(
            v("*perspective-current*"),
            format!("\"{}\"", root.display())
        );
    }
}

mod session_lib {
    use super::*;

    /// core + hooks + stubs for what session.scm reads from earlier files
    /// (persistence-dir → a unique sandbox, the perspectives accessors), then
    /// session.scm itself.
    fn engine() -> (ScriptEngine, UnboundedReceiver<ScriptOutcome>, String) {
        let (engine, rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/hooks.scm"))
            .unwrap();
        let dir = fresh_persistence_dir();
        engine
            .eval(&format!(
                r#"(define (persistence-dir) "{dir}")
                   (define *test-persp* #f)
                   (define (perspective-current) "/proj/a")
                   (define (perspective-restore-current! root) (set! *test-persp* root))"#
            ))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/session.scm"))
            .expect("session.scm loads");
        (engine, rx, dir)
    }

    fn v(engine: &ScriptEngine, q: &str) -> String {
        engine
            .eval(q)
            .unwrap_or_else(|e| panic!("{q}: {e}"))
            .value
            .unwrap_or_default()
    }

    #[test]
    fn escape_round_trips_newlines_tabs_and_backslashes() {
        let (engine, _rx, _) = engine();
        // Literal backslash-n (two chars), a real newline, a tab, a trailing
        // backslash, and a CR — all survive.
        let src = r#"(define s (string-append "a\\nb" "\n" "\tc\\" "\r" "d"))"#;
        engine.eval(src).unwrap();
        assert_eq!(
            v(&engine, "(equal? (session-unescape (session-escape s)) s)"),
            "#t"
        );
        // The escaped form is a single line with no raw tab.
        assert_eq!(
            v(&engine, r#"(string-contains? (session-escape s) "\n")"#),
            "#f"
        );
        assert_eq!(
            v(&engine, r#"(string-contains? (session-escape s) "\t")"#),
            "#f"
        );
    }

    #[test]
    fn savehist_serialize_parse_round_trip_and_bounds() {
        let (engine, _rx, _) = engine();
        engine
            .eval(
                r#"(define rings (list (cons "minibuffer" (list "a" "b\nc"))
                                       (cons "search" (list "foo"))
                                       (cons "command" (list "magit-status"))
                                       (cons "kill" (list "k1" "k\t2"))))"#,
            )
            .unwrap();
        assert_eq!(
            v(
                &engine,
                "(equal? (savehist-parse (savehist-serialize rings)) rings)"
            ),
            "#t"
        );
        // Per-ring cap keeps the NEWEST entries.
        engine.eval("(savehist-set-max 1)").unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(alist-ref (savehist-parse (savehist-serialize rings)) "minibuffer")"#
            ),
            r#"("b\nc")"#
        );
        // Kill ring opt-out: nothing written for it.
        engine.eval("(savehist-save-kill-ring #f)").unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(alist-ref (savehist-parse (savehist-serialize rings)) "kill")"#
            ),
            "()"
        );
    }

    #[test]
    fn savehist_save_then_load_restores_every_ring() {
        let (engine, _rx, dir) = engine();
        engine.set_session(SessionState {
            minibuffer_history: vec!["find me".into(), "two\nlines".into()],
            kill_ring: vec!["killed".into()],
            search_ring: vec!["needle".into()],
            command_history: vec!["magit-status".into()],
            ..Default::default()
        });
        engine.eval("(savehist-save)").unwrap();
        assert!(std::path::Path::new(&format!("{dir}/savehist")).exists());
        let out = engine.eval("(savehist-load)").unwrap();
        let mut rings: Vec<(String, Vec<String>)> = out
            .commands
            .iter()
            .filter_map(|c| match c {
                EditorCommand::SetSessionRing { ring, items } => {
                    Some((ring.clone(), items.clone()))
                }
                _ => None,
            })
            .collect();
        rings.sort();
        assert_eq!(
            rings,
            vec![
                ("command".to_string(), vec!["magit-status".to_string()]),
                ("kill".to_string(), vec!["killed".to_string()]),
                (
                    "minibuffer".to_string(),
                    vec!["find me".to_string(), "two\nlines".to_string()]
                ),
                ("search".to_string(), vec!["needle".to_string()]),
            ]
        );
    }

    #[test]
    fn layout_lines_round_trip_and_prune() {
        let (engine, _rx, _) = engine();
        engine
            .eval(
                r#"(define tree
                     (list 'split #f 0.3
                           (list 'leaf "main.rs" "/p/src/main.rs" 42 #t)
                           (list 'split #t 0.5
                                 (list 'leaf "*compilation*" "" 0 #f)
                                 (list 'leaf "lib.rs" "/p/src/lib.rs" 7 #f))))"#,
            )
            .unwrap();
        assert_eq!(
            v(
                &engine,
                "(equal? (desktop-lines->layout (desktop-layout->lines tree)) tree)"
            ),
            "#t"
        );
        // Dropping the fileless *compilation* leaf collapses its split.
        assert_eq!(
            v(
                &engine,
                r#"(desktop-prune-layout tree (lambda (l) (not (equal? (nth l 2) ""))))"#
            ),
            r#"(split #f 0.3 (leaf "main.rs" "/p/src/main.rs" 42 #t) (leaf "lib.rs" "/p/src/lib.rs" 7 #f))"#
        );
        assert_eq!(
            v(&engine, "(desktop-prune-layout tree (lambda (l) #f))"),
            "#f"
        );
        // Truncated input parses to #f, not half a tree.
        assert_eq!(
            v(
                &engine,
                r#"(desktop-lines->layout (list "split\th\t0.5" "leaf\t0\t1\ta\t/a"))"#
            ),
            "#f"
        );
    }

    /// The real path: the editor publishes a layout, desktop serializes it to
    /// disk text, parses it back, and `set-window-layout` queues exactly the
    /// tree that was published.
    #[test]
    fn desktop_file_round_trips_the_published_layout() {
        let (engine, _rx, _) = engine();
        let layout = LayoutSpec::Split {
            vertical: true,
            ratio: 0.25,
            a: Box::new(LayoutSpec::Leaf {
                buffer: "a.rs".into(),
                path: "/p/a.rs".into(),
                point: 3,
                selected: false,
            }),
            b: Box::new(LayoutSpec::Leaf {
                buffer: "b.rs".into(),
                path: "/p/b.rs".into(),
                point: 99,
                selected: true,
            }),
        };
        engine.set_session(SessionState {
            file_buffers: vec![("/p/a.rs".into(), 3), ("/p/b.rs".into(), 99)],
            layout: Some(layout.clone()),
            ..Default::default()
        });
        engine
            .eval(
                "(define parsed (desktop-parse (desktop-serialize (session-file-buffers) \
                 (window-layout) (perspective-current))))",
            )
            .unwrap();
        assert_eq!(
            v(&engine, "(car parsed)"),
            r#"(("/p/a.rs" 3) ("/p/b.rs" 99))"#
        );
        assert_eq!(v(&engine, "(nth parsed 2)"), r#""/proj/a""#);
        let out = engine.eval("(set-window-layout (cadr parsed))").unwrap();
        assert_eq!(out.value.as_deref(), Some("#t"));
        match out.commands.as_slice() {
            [EditorCommand::SetWindowLayout(spec)] => assert_eq!(spec, &layout),
            other => panic!("expected one SetWindowLayout, got {other:?}"),
        }
    }

    /// desktop-restore skips missing files, prunes their panes, and restores the
    /// perspective; a desktop whose panes all vanished still lands on a file.
    #[test]
    fn desktop_restore_skips_missing_files() {
        let (engine, _rx, dir) = engine();
        let real = format!("{dir}/real.txt");
        std::fs::write(&real, "hello").unwrap();
        let text = format!(
            "# macros desktop v1\nperspective\t{dir}\nbuffer\t2\t{real}\nbuffer\t0\t{dir}/gone.txt\n\
             split\th\t0.5\nleaf\t2\t1\treal.txt\t{real}\nleaf\t0\t0\tgone.txt\t{dir}/gone.txt"
        );
        engine
            .eval(&format!(
                "(define n (desktop-restore (desktop-parse {:?})))",
                text
            ))
            .map(|o| {
                let kinds: Vec<String> = o
                    .commands
                    .iter()
                    .map(|c| format!("{c:?}"))
                    .collect();
                assert!(
                    kinds.iter().any(|k| k.starts_with("RestoreFileBuffers")
                        && k.contains("real.txt")
                        && !k.contains("gone.txt")),
                    "{kinds:?}"
                );
                assert!(
                    o.commands.iter().any(|c| matches!(
                        c,
                        EditorCommand::SetWindowLayout(LayoutSpec::Leaf { path, selected: true, .. })
                            if path == &real
                    )),
                    "the split collapses onto the surviving pane: {kinds:?}"
                );
            })
            .unwrap();
        assert_eq!(v(&engine, "n"), "1");
        assert_eq!(v(&engine, "*test-persp*"), format!("{dir:?}"));
    }

    #[test]
    fn desktop_restore_preserves_terminal_only_session_and_cwd() {
        let (engine, _rx, _dir) = engine();
        let layout = LayoutSpec::Leaf {
            buffer: "zsh".into(),
            path: String::new(),
            point: 0,
            selected: true,
        };
        engine.set_session(SessionState {
            terminal_buffers: vec![SessionTerminal {
                name: "zsh".into(),
                cwd: "/proj/work".into(),
                auto_rename: true,
            }],
            layout: Some(layout.clone()),
            ..Default::default()
        });
        let out = engine
            .eval(
                "(define n (desktop-restore (desktop-parse (desktop-serialize \
                 (session-file-buffers) (window-layout) (perspective-current) \
                 (tab-group-layouts) (session-terminal-buffers)))))",
            )
            .unwrap();
        assert_eq!(v(&engine, "n"), "1");
        assert_eq!(v(&engine, "(desktop-restored?)"), "#t");
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RestoreTerminalBuffers(terms)
                    if terms == &[SessionTerminal {
                        name: "zsh".into(),
                        cwd: "/proj/work".into(),
                        auto_rename: true,
                    }]
            )),
            "expected RestoreTerminalBuffers: {:?}",
            out.commands
        );
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::SetWindowLayout(spec) if spec == &layout
            )),
            "expected SetWindowLayout for terminal leaf: {:?}",
            out.commands
        );
    }

    #[test]
    fn desktop_restore_preserves_terminals_in_splits_and_tab_groups_when_file_missing() {
        let (engine, _rx, dir) = engine();
        let term1 = SessionTerminal {
            name: "api".into(),
            cwd: "/proj/api".into(),
            auto_rename: false,
        };
        let term2 = SessionTerminal {
            name: "zsh · cargo test".into(),
            cwd: "/proj/web".into(),
            auto_rename: true,
        };
        let g1 = LayoutSpec::Leaf {
            buffer: "api".into(),
            path: String::new(),
            point: 0,
            selected: true,
        };
        let g2 = LayoutSpec::Split {
            vertical: false,
            ratio: 0.5,
            a: Box::new(LayoutSpec::Leaf {
                buffer: "gone.rs".into(),
                path: format!("{dir}/gone.rs"),
                point: 0,
                selected: false,
            }),
            b: Box::new(LayoutSpec::Leaf {
                buffer: "zsh · cargo test".into(),
                path: String::new(),
                point: 0,
                selected: true,
            }),
        };
        engine.set_session(SessionState {
            file_buffers: vec![(format!("{dir}/gone.rs"), 0)],
            terminal_buffers: vec![term1.clone(), term2.clone()],
            layout: Some(g2.clone()),
            tab_group_layouts: vec![(false, g1.clone()), (true, g2)],
            ..Default::default()
        });
        let out = engine
            .eval(
                "(define n (desktop-restore (desktop-parse (desktop-serialize \
                 (session-file-buffers) (window-layout) #f \
                 (tab-group-layouts) (session-terminal-buffers)))))",
            )
            .unwrap();
        assert_eq!(v(&engine, "n"), "2");
        let expected_terms = vec![term1.clone(), term2.clone()];
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RestoreTerminalBuffers(terms) if terms == &expected_terms
            )),
            "expected both terminals restored: {:?}",
            out.commands
        );
        let expected_g2 = LayoutSpec::Leaf {
            buffer: "zsh · cargo test".into(),
            path: String::new(),
            point: 0,
            selected: true,
        };
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::SetTabGroupLayouts(gs)
                    if gs.len() == 2 && !gs[0].0 && gs[1].0 && gs[0].1 == g1 && gs[1].1 == expected_g2
            )),
            "expected both tab groups with missing file pruned: {:?}",
            out.commands
        );
    }

    #[test]
    fn desktop_clear_deletes_file_and_stops_autosave() {
        let (engine, _rx, dir) = engine();
        engine.set_options(std::collections::HashMap::from([(
            "restore-last-opened-files".to_string(),
            crate::settings::OptionValue::Bool(true),
        )]));
        engine.eval("(set! *desktop-primary* #t)").unwrap();
        engine.set_session(SessionState::default());
        engine.eval("(session-save-all)").unwrap();
        let file = format!("{dir}/desktop");
        assert!(std::path::Path::new(&file).exists(), "autosave wrote it");
        engine.eval("(desktop-clear)").unwrap();
        assert!(!std::path::Path::new(&file).exists());
        engine.eval("(session-save-all)").unwrap();
        assert!(
            !std::path::Path::new(&file).exists(),
            "cleared desktop isn't rewritten by autosave"
        );
        // desktop-save re-arms (it goes through session-refresh first).
        let out = engine.eval("(desktop-save)").unwrap();
        assert!(
            out.commands.iter().any(
                |c| matches!(c, EditorCommand::SessionRefresh(cb) if cb == "desktop--save-now")
            )
        );
        assert_eq!(v(&engine, "(desktop-auto-save?)"), "#t");
    }

    #[test]
    fn desktop_restore_and_autosave_default_off_and_honor_option() {
        let (engine, _rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/hooks.scm"))
            .unwrap();
        let dir = fresh_persistence_dir();
        engine
            .eval(&format!(
                r#"(define (persistence-dir) "{dir}")
                   (define (perspective-current) #f)
                   (define (perspective-restore-current! root) #f)
                   (define (session-claim-primary!) #t)"#
            ))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/session.scm"))
            .expect("session.scm loads");

        let real = format!("{dir}/saved.txt");
        std::fs::write(&real, "hello").unwrap();
        let desktop_path = format!("{dir}/desktop");
        let saved_desktop =
            format!("# macros desktop v1\nbuffer\t2\t{real}\nleaf\t2\t1\tsaved.txt\t{real}");
        std::fs::write(&desktop_path, &saved_desktop).unwrap();

        // Off by default: startup neither restores the saved desktop nor arms autosave.
        assert_eq!(v(&engine, "(desktop-save-enabled?)"), "#f");
        let out = engine.eval("(session-startup)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RestoreFileBuffers(_))),
            "desktop should not restore by default: {:?}",
            out.commands
        );
        assert_eq!(v(&engine, "(desktop-auto-save?)"), "#f");
        engine.set_session(SessionState::default());
        engine.eval("(session-save-all)").unwrap();
        assert_eq!(
            std::fs::read_to_string(&desktop_path).unwrap(),
            saved_desktop,
            "autosave should not overwrite desktop while option is off"
        );

        // Turning `restore-last-opened-files` on enables restore on startup and autosave.
        engine.set_options(std::collections::HashMap::from([(
            "restore-last-opened-files".to_string(),
            crate::settings::OptionValue::Bool(true),
        )]));
        assert_eq!(v(&engine, "(desktop-save-enabled?)"), "#t");
        let out = engine.eval("(session-startup)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RestoreFileBuffers(entries)
                    if entries.iter().any(|(p, _)| p == &real))),
            "expected saved file to restore when option is on: {:?}",
            out.commands
        );
        assert_eq!(v(&engine, "(desktop-auto-save?)"), "#t");

        // `(desktop-save-mode #f)` overrides and queues `set-option`; a live
        // option watcher notification clears the override so Settings wins live.
        let out = engine.eval("(desktop-save-mode #f)").unwrap();
        assert!(out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::SetOption(k, crate::settings::OptionValue::Bool(false))
                if k == "restore-last-opened-files"
        )));
        assert_eq!(v(&engine, "(desktop-save-enabled?)"), "#f");
        engine
            .eval(r#"(run-option-watchers "restore-last-opened-files")"#)
            .unwrap();
        assert_eq!(v(&engine, "(desktop-save-enabled?)"), "#t");
    }

    /// The after-init entry point and the autosave tick run cleanly and keep
    /// the timer armed (by name — run-with-timer takes a string callback).
    #[test]
    fn startup_and_autosave_tick_arm_the_timer() {
        let (engine, _rx, _) = engine();
        let timer = |out: &EvalResult| {
            out.commands.iter().any(|c| {
                matches!(c, EditorCommand::RunWithTimer { ms: 300000, callback }
                    if callback == "session-autosave-tick")
            })
        };
        let out = engine.eval("(session-startup)").expect("startup runs");
        assert!(timer(&out), "{:?}", out.commands);
        let out = engine.eval("(session-autosave-tick)").expect("tick runs");
        assert!(timer(&out), "{:?}", out.commands);
        assert!(
            out.commands.iter().any(
                |c| matches!(c, EditorCommand::SessionRefresh(cb) if cb == "session-save-all")
            )
        );
        // Opting out from init.scm turns the whole thing off.
        engine
            .eval("(savehist-mode #f) (desktop-save-mode #f)")
            .unwrap();
        assert_eq!(v(&engine, "(desktop-auto-save?)"), "#f");
    }

    /// Launched on explicit files: even with restore enabled, the saved desktop
    /// is neither restored nor overwritten by the quit/autosave path.
    #[test]
    fn file_launch_leaves_the_saved_desktop_alone() {
        let (engine, _rx, dir) = engine();
        engine.set_options(std::collections::HashMap::from([(
            "restore-last-opened-files".to_string(),
            crate::settings::OptionValue::Bool(true),
        )]));
        let file = format!("{dir}/desktop");
        std::fs::write(&file, "saved desktop").unwrap();
        engine
            .eval(r#"(session-set-launch-files! (list "notes.txt"))"#)
            .unwrap();
        let out = engine.eval("(session-startup)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RestoreFileBuffers(_))),
            "restored the desktop: {:?}",
            out.commands
        );
        assert_eq!(v(&engine, "(desktop-auto-save?)"), "#f");
        engine.set_session(SessionState::default());
        engine.eval("(session-save-all)").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved desktop");
    }

    #[test]
    fn session_hooks_are_registered() {
        let (engine, _rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/hooks.scm"))
            .unwrap();
        engine
            .eval(
                r#"(define (persistence-dir) "/nonexistent-session-test")
                   (define (perspective-current) #f)
                   (define (perspective-restore-current! r) #f)"#,
            )
            .unwrap();
        let out = engine
            .eval(include_str!("../../../scheme/session.scm"))
            .unwrap();
        let hooks: Vec<String> = out
            .commands
            .iter()
            .filter_map(|c| match c {
                EditorCommand::AddHook(hook, _) => Some(hook.clone()),
                _ => None,
            })
            .collect();
        assert!(hooks.contains(&"after-init-hook".to_string()), "{hooks:?}");
        assert!(hooks.contains(&"kill-emacs-hook".to_string()), "{hooks:?}");
    }
}

mod bookmarks_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "bookmarks");
        engine
    }

    fn v(engine: &ScriptEngine, q: &str) -> String {
        engine
            .eval(q)
            .unwrap_or_else(|e| panic!("{q}: {e}"))
            .value
            .unwrap_or_default()
    }

    #[test]
    fn reader_parses_strings_numbers_dotted_pairs_and_comments() {
        let engine = engine();
        let src = concat!(
            ";; a comment the reader must skip\n",
            "(\"work\"\n",
            "  (filename . \"~/org/Work.org\")\n",
            "  (position . 123)\n",
            "  (line . 4)\n",
            "  (column . 2)\n",
            "  (front-context-string . \"* MiView\")\n",
            "  (rear-context-string . \"\"))\n"
        );
        engine
            .eval(&format!("(define got (bm--read-all {:?}))", src))
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(equal? got '(("work"
                    ("filename" . "~/org/Work.org")
                    ("position" . 123)
                    ("line" . 4)
                    ("column" . 2)
                    ("front-context-string" . "* MiView")
                    ("rear-context-string" . ""))))"#
            ),
            "#t"
        );
    }

    #[test]
    fn escape_round_trips_quotes_backslashes_and_control_chars() {
        let engine = engine();
        engine
            .eval(r#"(define s (string-append "a\"b\\c" "\n" "x\ty\rd"))"#)
            .unwrap();
        // The escaped form is one line with no raw quote/tab/newline…
        assert_eq!(v(&engine, r#"(string-contains? (bm-escape s) "\n")"#), "#f");
        // …and parse(escape(s)) == s.
        engine
            .eval(r#"(define rt (car (bm--read-all (string-append "\"" (bm-escape s) "\""))))"#)
            .unwrap();
        assert_eq!(v(&engine, "(equal? rt s)"), "#t");
    }

    #[test]
    fn store_writes_file_and_load_restores() {
        let engine = engine();
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        engine
            .eval(r#"(bookmark-store "home" "~/org/Home.org" 0 0 0 "" "")"#)
            .unwrap();
        // Newest set wins on a name collision.
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work2.org" 5 0 0 "" "")"#)
            .unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "2");
        let file = v(&engine, "(bookmarks-file)");
        let file = file.trim_matches('"').to_string();
        let text = std::fs::read_to_string(&file).expect("bookmark file written");
        assert!(text.contains(";;;; Macros Bookmark Format Version 1"));
        assert!(text.contains(r#""~/org/Work2.org""#));
        assert!(text.contains(r#""~/org/Home.org""#));

        // A fresh load from disk restores everything, with the file's comments
        // and header skipped.
        engine.eval("(set! *bookmarks* '())").unwrap();
        engine.eval("(bm-load)").unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "2");
        assert_eq!(
            v(
                &engine,
                r#"(alist-ref (alist-ref *bookmarks* "work") "position")"#
            ),
            "5"
        );
        assert_eq!(
            v(
                &engine,
                r#"(alist-ref (alist-ref *bookmarks* "home") "filename")"#
            ),
            r#""~/org/Home.org""#
        );
    }

    #[test]
    fn candidates_select_by_exact_string_even_with_a_separator_in_the_name() {
        let engine = engine();
        // A name containing the display separator itself must round-trip.
        engine
            .eval(r#"(bookmark-store "a — b" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        assert_eq!(v(&engine, "(length (bm-candidates))"), "1");
        // Selection matches the whole candidate string against every
        // bookmark's rendered line (Emacs-style: no parsing of the display);
        // a jump actually queues the file open.
        let out = engine
            .eval(r#"(bm-jump-selected (car (bm-candidates)))"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::OpenFile(p) if p == "~/org/Work.org")),
            "no open queued for the known selection: {:?}",
            out.commands
        );
        // An unknown selection says so instead of jumping.
        let out = engine
            .eval(r#"(bm-jump-selected "nope — ~/x.org")"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m.contains("No such bookmark"))),
            "no message for the unknown selection: {:?}",
            out.commands
        );
        // Delete removes both the a-list entry and (after the rewrite) the file's.
        engine.eval(r#"(bm-delete-named! "a — b")"#).unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "0");
        engine.eval("(bm-load)").unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "0");
    }

    #[test]
    fn rename_keeps_the_entry_fields() {
        let engine = engine();
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        // Drive the extracted rename mutation directly (the command itself
        // goes through interactive read-string).
        engine.eval(r#"(bm-rename! "work" "wurk")"#).unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "1");
        // The renamed entry is still ("name" (field . value) …): jumping and
        // serializing read its fields, so a flattened entry fails here loudly.
        assert_eq!(
            v(
                &engine,
                r#"(bm-field (alist-ref *bookmarks* "wurk") "filename")"#
            ),
            r#""~/org/Work.org""#
        );
        assert_eq!(
            v(
                &engine,
                r#"(bm-field (alist-ref *bookmarks* "wurk") "front-context-string")"#
            ),
            r#""* MiView""#
        );
        // Renaming onto an existing name is refused (it would delete that
        // entry) — and silently at that; the fields are untouched.
        engine
            .eval(r#"(bookmark-store "other" "~/org/Other.org" 1 0 0 "" "")"#)
            .unwrap();
        engine.eval(r#"(bm-rename! "wurk" "other")"#).unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "2");
        assert_eq!(
            v(
                &engine,
                r#"(bm-field (alist-ref *bookmarks* "wurk") "filename")"#
            ),
            r#""~/org/Work.org""#
        );
        // …and the file on disk round-trips through a fresh load.
        engine.eval("(set! *bookmarks* '())").unwrap();
        engine.eval("(bm-load)").unwrap();
        assert_eq!(v(&engine, "(length *bookmarks*)"), "2");
        assert_eq!(
            v(
                &engine,
                r#"(bm-field (alist-ref *bookmarks* "wurk") "position")"#
            ),
            "123"
        );
    }

    #[test]
    fn commands_registered_for_mx() {
        let engine = engine();
        for c in [
            "bookmark-set",
            "bookmark-jump",
            "helm-bookmarks",
            "bookmark-delete",
            "bookmark-rename",
        ] {
            assert_eq!(
                engine
                    .eval(&format!(
                        r#"(if (member "{c}" *interactive-commands*) "y" "n")"#
                    ))
                    .unwrap()
                    .value
                    .unwrap(),
                "\"y\"",
                "{c} not registered"
            );
        }
    }

    #[test]
    fn org_capture_sets_last_stored_bookmark() {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "org");
        // Append after two complete lines: the bookmark lands on line 2, byte 4.
        engine
            .eval(r#"(org--bookmark-last-stored "~/org/inbox.org" "a\nb\n" "" "* TODO x")"#)
            .unwrap();
        let e = v(
            &engine,
            r#"(alist-ref *bookmarks* "org-capture-last-stored")"#,
        );
        assert!(e.contains("2"), "line field: {e}");
        assert!(
            v(
                &engine,
                r#"(equal? (alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "position") 4)"#
            ) == "#t",
            "position field: {e}"
        );

        // A file not ending in a newline gets the joining "\n" first, so the
        // headline lands one line BELOW the newline count of `existing` alone.
        engine
            .eval(r#"(org--bookmark-last-stored "~/org/inbox.org" "a" "\n" "* TODO y")"#)
            .unwrap();
        let e = v(
            &engine,
            r#"(alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "line")"#,
        );
        assert_eq!(e, "1", "line with joining newline: {e}");
        assert_eq!(
            v(
                &engine,
                r#"(equal? (alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "position") 2)"#
            ),
            "#t",
            "position with joining newline"
        );
    }

    /// Play the editor's side of `edit-file-text`: check the capture asked for
    /// `path`'s text, hand the callback `existing`, and return what it answered
    /// with `set-file-text`.
    fn answer_file_edit(engine: &ScriptEngine, cmds: &[EditorCommand], existing: &str) -> String {
        let (path, callback) = cmds
            .iter()
            .find_map(|c| match c {
                EditorCommand::EditFileText { path, callback } => Some((path, callback)),
                _ => None,
            })
            .expect("capture should ask for the target's text");
        let answer = engine
            .eval(&format!(
                "({callback} {} {})",
                crate::script::steel_quote(path),
                crate::script::steel_quote(existing)
            ))
            .unwrap();
        answer
            .commands
            .into_iter()
            .find_map(|c| match c {
                EditorCommand::SetFileText { path: p, text } if &p == path => Some(text),
                _ => None,
            })
            .expect("the callback should answer with set-file-text")
    }

    #[test]
    fn org_capture_under_headline_lands_on_the_inserted_item() {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "org");
        // The capture never touches the file itself: it asks the editor for
        // the target's text (an open buffer's, if any) and answers with the
        // new text, so the path only has to pass org--resolve-path.
        let path = "/tmp/capture.org";
        let commit = |item: &str| {
            engine
                .eval(&format!(
                    r#"(org--capture-commit (list "t" "T" (list "file+headline" "{path}" "Inbox")) "{item}")"#
                ))
                .unwrap()
                .commands
        };
        // A "file+headline" capture files the text as a child of the headline,
        // AFTER its subtree end — the bookmark must land on the inserted item,
        // not on the parent headline.
        let text = answer_file_edit(&engine, &commit("* TODO x"), "** Inbox\n* Other\n");
        // "** Inbox" (line 0) has no body, so the item is inserted at line 1:
        // position = bytes of the one preceding line + its newline.
        let e = v(
            &engine,
            r#"(alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "line")"#,
        );
        assert_eq!(e, "1", "headline-capture line: {e}");
        assert_eq!(
            v(
                &engine,
                r#"(equal? (alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "position") 9)"#
            ),
            "#t",
            "headline-capture position"
        );
        assert!(
            text.contains("*** TODO x"),
            "item not filed as a child: {text}"
        );

        // A second capture under the same headline lands below the first item.
        let text = answer_file_edit(&engine, &commit("* TODO y"), &text);
        let e = v(
            &engine,
            r#"(alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "line")"#,
        );
        assert_eq!(e, "2", "second capture line: {e}");
        assert_eq!(
            v(
                &engine,
                r#"(equal? (alist-ref (cdr (alist-ref *bookmarks* "org-capture-last-stored")) "position") 20)"#
            ),
            "#t",
            "second capture position"
        );
        assert_eq!(text, "** Inbox\n*** TODO x\n*** TODO y\n* Other\n");

        // With no such headline the item is appended to the end.
        let text = answer_file_edit(
            &engine,
            &engine
                .eval(&format!(
                    r#"(org--capture-commit (list "t" "T" (list "file+headline" "{path}" "Nope")) "* TODO z")"#
                ))
                .unwrap()
                .commands,
            "* Other",
        );
        assert_eq!(text, "* Other\n* TODO z\n");
    }

    #[test]
    fn org_simple_capture_appends_through_the_editor() {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "org");
        engine
            .eval(r#"(org-set-capture-file "/tmp/inbox.org")"#)
            .unwrap();
        let cmds = engine
            .eval(r#"(org--capture-finish "  buy milk ")"#)
            .unwrap()
            .commands;
        // The capture is never written straight to disk (where a buffer
        // visiting the file would lose it on its next save).
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::SetFileText { .. })),
            "capture must wait for the target's current text: {cmds:?}"
        );
        let text = answer_file_edit(&engine, &cmds, "* DONE a");
        assert_eq!(text, "* DONE a\n* TODO buy milk\n");
    }

    #[test]
    fn annotation_round_trips_through_file_store_and_re_set() {
        let engine = engine();
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        assert_eq!(v(&engine, r#"(bookmark-annotation "work")"#), "#f");

        engine
            .eval(r#"(bookmark-set-annotation! "work" "the chapter I keep losing")"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(bookmark-annotation "work")"#),
            "\"the chapter I keep losing\""
        );

        // The file on disk carries the field, and a fresh load restores it.
        let file = v(&engine, "(bookmarks-file)");
        let file = file.trim_matches('"').to_string();
        let text = std::fs::read_to_string(&file).expect("bookmark file written");
        assert!(text.contains(r#"(annotation . "the chapter I keep losing")"#));
        engine.eval("(set! *bookmarks* '())").unwrap();
        engine.eval("(bm-load)").unwrap();
        assert_eq!(
            v(&engine, r#"(bookmark-annotation "work")"#),
            "\"the chapter I keep losing\""
        );

        // Re-setting the bookmark (new position) keeps the annotation — it
        // describes the target, not the point.
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 999 8 0 "" "")"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(bookmark-annotation "work")"#),
            "\"the chapter I keep losing\""
        );
        assert_eq!(
            v(
                &engine,
                r#"(bm-field (alist-ref *bookmarks* "work") "position")"#
            ),
            "999"
        );

        // Empty input clears the annotation, and the field drops off disk.
        engine
            .eval(r#"(bookmark-set-annotation! "work" "")"#)
            .unwrap();
        assert_eq!(v(&engine, r#"(bookmark-annotation "work")"#), "#f");
        let file = v(&engine, "(bookmarks-file)");
        let text = std::fs::read_to_string(file.trim_matches('"')).unwrap();
        assert!(!text.contains("annotation"), "cleared field still on disk");
    }

    #[test]
    fn annotated_bookmarks_render_as_helm_marginalia_pairs() {
        let engine = engine();
        engine
            .eval(r#"(bookmark-store "plain" "~/org/P.org" 0 0 0 "" "")"#)
            .unwrap();
        engine
            .eval(r#"(bookmark-store "noted" "~/org/N.org" 0 0 0 "" "")"#)
            .unwrap();
        engine
            .eval(r#"(bookmark-set-annotation! "noted" "review me")"#)
            .unwrap();

        // The annotated one is a (candidate annotation) pair; the plain one a
        // bare string. Only the candidate string is matched back on selection.
        let sel = v(
            &engine,
            r#"(bm-candidate (cons "noted" (alist-ref *bookmarks* "noted")))"#,
        );
        assert!(sel.contains("noted — ~/org/N.org"), "candidate line: {sel}");
        assert_eq!(
            v(&engine, r#"(length (filter pair? (bm-candidates)))"#),
            "1",
            "exactly one pair: {:?}",
            v(&engine, "(bm-candidates)")
        );
        assert_eq!(
            v(
                &engine,
                r#"(equal? (cadr (car (filter pair? (bm-candidates)))) "review me")"#
            ),
            "#t"
        );
        // Selection still matches the displayed line, annotation or not — and
        // a jump actually queues the file open.
        let out = engine
            .eval(r#"(bm-jump-selected "noted — ~/org/N.org")"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::OpenFile(p) if p == "~/org/N.org")),
            "no open queued for the annotated selection: {:?}",
            out.commands
        );
    }

    #[test]
    fn save_load_and_after_jump_hooks_dispatch_by_name() {
        let engine = engine();
        // bm-save fires the save hook on every rewrite (saving is automatic).
        let out = engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(h) if h == "bookmark-save-hook")),
            "no save hook in {:?}",
            out.commands
        );
        // And bm-load the load hook (fires here even with no file yet).
        let out = engine.eval("(bm-load)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(h) if h == "bookmark-load-hook")),
            "no load hook in {:?}",
            out.commands
        );

        // A jump must NOT fire the after-jump hook straight away — the goto
        // parks until the file loads. The hook waits behind the pending visit.
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        let out = engine.eval(r#"(bm-jump "work")"#).unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(h) if h == "bookmark-after-jump-hook")),
            "fired before landing: {:?}",
            out.commands
        );
        // Once the visit has landed (the goto step clears *visit-pending* and
        // flags *visit-result* 'landed), the poller fires the hook exactly once.
        engine
            .eval("(set! *visit-pending* #f) (set! *visit-result* 'landed)")
            .unwrap();
        let out = engine.eval("(bm--after-jump-step)").unwrap();
        assert_eq!(
            out.commands
                .iter()
                .filter(
                    |c| matches!(c, EditorCommand::RunHook(h) if h == "bookmark-after-jump-hook")
                )
                .count(),
            1,
            "no after-jump hook once landed: {:?}",
            out.commands
        );
        // …and not a second time: the pending flag is spent.
        let out = engine.eval("(bm--after-jump-step)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(_))),
            "hook re-fired: {:?}",
            out.commands
        );

        // Two jumps issued before the first visit lands each stay owed a
        // fire: the counter merges NOTHING — the landing pays every jump.
        // (Each goto-when-visiting re-arms *visit-pending*, so it's cleared
        // again here — the landing the harness simulates.)
        engine.eval(r#"(bm-jump "work")"#).unwrap();
        engine.eval(r#"(bm-jump "work")"#).unwrap();
        engine
            .eval("(set! *visit-pending* #f) (set! *visit-result* 'landed)")
            .unwrap();
        let out = engine.eval("(bm--after-jump-step)").unwrap();
        assert_eq!(
            out.commands
                .iter()
                .filter(
                    |c| matches!(c, EditorCommand::RunHook(h) if h == "bookmark-after-jump-hook")
                )
                .count(),
            2,
            "consecutive jumps should each fire: {:?}",
            out.commands
        );
        // A jump whose visit TIMED OUT (the file never became current) pays
        // nothing: the hook must not fire on a failed jump.
        engine.eval(r#"(bm-jump "work")"#).unwrap();
        engine
            .eval("(set! *visit-pending* #f) (set! *visit-result* 'timed-out)")
            .unwrap();
        let out = engine.eval("(bm--after-jump-step)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(_))),
            "hook fired on a timed-out jump: {:?}",
            out.commands
        );
        assert_eq!(v(&engine, "*bm-jumps-owed*"), "0", "owed not drained");
        engine
            .eval("(set! *visit-pending* #f) (set! *visit-result* 'landed)")
            .unwrap();
        let out = engine.eval("(bm--after-jump-step)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(_))),
            "counter not drained: {:?}",
            out.commands
        );
    }

    #[test]
    fn annotation_edit_command_registered_and_prompts_prefilled() {
        let engine = engine();
        assert_eq!(
            engine
                .eval(r#"(if (member "bookmark-edit-annotation" *interactive-commands*) "y" "n")"#)
                .unwrap()
                .value
                .unwrap(),
            "\"y\""
        );
        engine
            .eval(r#"(bookmark-store "work" "~/org/Work.org" 123 4 2 "* MiView" "")"#)
            .unwrap();
        engine
            .eval(r#"(bookmark-set-annotation! "work" "chapter 3")"#)
            .unwrap();
        // The extracted prompt helper carries the current annotation as the
        // initial minibuffer text; empty input clears it (the ! setter).
        engine.eval(r#"(bm-annotation-prompt "")"#).unwrap(); // no bookmark named ""
        assert_eq!(
            v(&engine, r#"(bookmark-annotation "work")"#),
            "\"chapter 3\""
        );
        engine.eval(r#"(bm-annotation-prompt "no-such")"#).unwrap();
        assert_eq!(
            v(&engine, r#"(bookmark-annotation "work")"#),
            "\"chapter 3\""
        );
    }
}

mod startup_buffer {
    use super::*;
    use crate::settings::OptionValue;

    /// Build an engine with `welcome.scm` and its declared deps, with a
    /// `*scratch*` snapshot active so `startup-open-initial-buffer` sees the
    /// real pre-hook state.
    fn engine() -> (ScriptEngine, UnboundedReceiver<ScriptOutcome>) {
        let (engine, rx) = ScriptEngine::new();
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(true)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("empty".to_string()),
            ),
        ]));
        engine.set_snapshot(EditorSnapshot {
            name: "*scratch*".to_string(),
            directory: "/tmp/proj".to_string(),
            ..EditorSnapshot::default()
        });
        for src in crate::runtime::script_with_deps("welcome") {
            engine.eval(src).expect("welcome + deps should load");
        }
        (engine, rx)
    }

    #[test]
    fn welcome_registers_after_init_hook_after_session_without_eager_spawn() {
        let (engine, _rx) = ScriptEngine::new();
        engine.set_snapshot(EditorSnapshot {
            name: "*scratch*".to_string(),
            ..EditorSnapshot::default()
        });
        let mut after_init_hooks = Vec::new();
        for src in crate::runtime::script_with_deps("welcome") {
            let out = engine.eval(src).expect("startup script");
            // Loading startup scripts must not eagerly spawn a PTY or render
            // `*welcome*` before user config, session restore, and CLI files.
            assert!(
                !out.commands
                    .iter()
                    .any(|c| matches!(c, EditorCommand::MakeTerminal(_))),
                "startup script eagerly spawned a terminal"
            );
            assert!(
                !out.commands.iter().any(|c| matches!(
                    c,
                    EditorCommand::RenderBuffer { name, .. } if name == "*welcome*"
                )),
                "startup script eagerly rendered *welcome*"
            );
            for cmd in out.commands {
                if let EditorCommand::AddHook(hook, fn_name) = cmd
                    && hook == "after-init-hook"
                {
                    after_init_hooks.push(fn_name);
                }
            }
        }
        let session_pos = after_init_hooks
            .iter()
            .position(|f| f == "session-startup")
            .expect("session-startup hook registered");
        let startup_pos = after_init_hooks
            .iter()
            .position(|f| f == "startup-open-initial-buffer")
            .expect("startup-open-initial-buffer hook registered");
        assert!(
            session_pos < startup_pos,
            "session-startup must run before startup-open-initial-buffer: {after_init_hooks:?}"
        );
    }

    #[test]
    fn startup_buffer_honors_option_and_skips_when_files_or_restored_buffer_present() {
        let (engine, _rx) = engine();

        // Default (`show-welcome-screen = #t`, `startup-buffer = "empty"`)
        // renders `*welcome*` without spawning a terminal.
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RenderBuffer { name, .. } if name == "*welcome*"
            )),
            "expected default show-welcome-screen=#t to render *welcome*: {:?}",
            out.commands
        );
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::MakeTerminal(_))),
            "welcome mode should not spawn a terminal"
        );

        // Even with `startup-buffer = "terminal"`, `show-welcome-screen = #t`
        // still opens `*welcome*` on startup.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(true)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("terminal".to_string()),
            ),
        ]));
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RenderBuffer { name, .. } if name == "*welcome*"
            )),
            "expected show-welcome-screen=#t to render *welcome* regardless of startup-buffer: {:?}",
            out.commands
        );

        // Turning `show-welcome-screen` off falls back to `startup-buffer`
        // (default "empty") and opens a plain empty buffer.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(false)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("empty".to_string()),
            ),
        ]));
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            matches!(out.commands.as_slice(), [EditorCommand::NewEmptyBuffer]),
            "expected show-welcome-screen=#f + default empty to open a plain empty buffer: {:?}",
            out.commands
        );

        // With `show-welcome-screen = #f`, "terminal" opens an auto-named terminal.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(false)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("terminal".to_string()),
            ),
        ]));
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::MakeTerminal(a) if a.name.is_empty())),
            "expected startup-buffer=\"terminal\" to open an auto-named terminal: {:?}",
            out.commands
        );

        // With `show-welcome-screen = #f`, "prose" opens a Writer buffer.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(false)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("prose".to_string()),
            ),
        ]));
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            matches!(
                out.commands.as_slice(),
                [EditorCommand::Prose(crate::prose::cmd::ProseCmd::NewEmpty)]
            ),
            "expected startup-buffer=\"prose\" to open a prose buffer: {:?}",
            out.commands
        );

        // With `show-welcome-screen = #f`, "scratch" leaves `*scratch*` untouched.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(false)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("scratch".to_string()),
            ),
        ]));
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands.is_empty(),
            "startup-buffer=\"scratch\" should emit no commands: {:?}",
            out.commands
        );

        // With `show-welcome-screen = #f`, "empty", alias "new", and legacy
        // "welcome" all open a plain empty buffer.
        for val in ["empty", "new", "welcome"] {
            engine.set_options(std::collections::HashMap::from([
                ("show-welcome-screen".to_string(), OptionValue::Bool(false)),
                (
                    "startup-buffer".to_string(),
                    OptionValue::Str(val.to_string()),
                ),
            ]));
            let out = engine.eval("(startup-open-initial-buffer)").unwrap();
            assert!(
                matches!(out.commands.as_slice(), [EditorCommand::NewEmptyBuffer]),
                "expected startup-buffer={val:?} with show-welcome-screen=#f to open a plain empty buffer: {:?}",
                out.commands
            );
        }

        // Back to default (`show-welcome-screen = #t`): launching with explicit
        // CLI files skips it.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(true)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("empty".to_string()),
            ),
        ]));
        engine
            .eval(r#"(session-set-launch-files! (list "README.md"))"#)
            .unwrap();
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands.is_empty(),
            "CLI file launch should not open startup buffer: {:?}",
            out.commands
        );
        engine.eval("(session-set-launch-files! #f)").unwrap();

        // When desktop restore or init.scm already switched away from `*scratch*`,
        // skip replacing it with the welcome/startup buffer.
        engine.set_snapshot(EditorSnapshot {
            name: "Cargo.toml".to_string(),
            directory: "/tmp/proj".to_string(),
            ..EditorSnapshot::default()
        });
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands.is_empty(),
            "restored/active file buffer should not be replaced by startup buffer: {:?}",
            out.commands
        );

        // Even if the snapshot still reads `*scratch*`, once `desktop-restore`
        // restored a terminal/file session, `startup-open-initial-buffer` skips.
        engine.set_snapshot(EditorSnapshot {
            name: "*scratch*".to_string(),
            directory: "/tmp/proj".to_string(),
            ..EditorSnapshot::default()
        });
        engine
            .eval(r##"(desktop-restore (desktop-parse "# macros desktop v1\nterminal\t1\tzsh\t/tmp/proj\nleaf\t0\t1\tzsh\t"))"##)
            .unwrap();
        let out = engine.eval("(startup-open-initial-buffer)").unwrap();
        assert!(
            out.commands.is_empty(),
            "restored desktop session should not be replaced by welcome/startup buffer: {:?}",
            out.commands
        );
    }

    #[test]
    fn welcome_renders_centered_gradient_logo_and_icon_cards() {
        let (engine, _rx) = engine();
        engine.set_snapshot(EditorSnapshot {
            name: "*scratch*".to_string(),
            directory: "/tmp/proj".to_string(),
            viewport_cols: 120,
            viewport_rows: 46,
            ..EditorSnapshot::default()
        });

        let out = engine.eval("(welcome)").expect("(welcome) should succeed");
        let text = out
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::RenderBuffer { name, text, .. } if name == "*welcome*" => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .expect("(welcome) must render *welcome*");

        // Old figlet "MACROS" text is gone; new quadrant-block `()` emblem is present.
        assert!(
            !text.contains("|  \\/  |"),
            "old MACROS figlet should be removed"
        );
        assert!(text.contains("▟████▘"), "expected Macros () block logo");
        assert!(
            text.contains("Getting Started"),
            "expected Getting Started card"
        );
        assert!(
            text.contains("Recent Projects"),
            "expected Recent Projects card"
        );

        // Viridis gradient faces and Macros Plot font bindings are installed.
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetFace(f, col) if f == "welcome-logo-m-0" && col == "#fde725")),
            "expected top solar-yellow viridis stop"
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetFace(f, col) if f == "welcome-logo-m-14" && col == "#365c8d")),
            "expected bottom indigo-blue viridis stop"
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetFaceFont(f, fam) if f == "welcome-logo-m-0" && fam == "Macros Plot")),
            "logo faces must bind the Macros Plot font"
        );

        // Sub-line gradient overlays and Lucide SVG icons are emitted.
        let logo_overlays = out
            .commands
            .iter()
            .filter(|c| matches!(c, EditorCommand::OverlayFace { face, .. } if face.starts_with("welcome-logo-")))
            .count();
        assert!(
            logo_overlays >= 60,
            "expected multi-segment 2D gradient overlays across 15 logo rows, got {logo_overlays}"
        );
        let rule_overlays = out
            .commands
            .iter()
            .filter(|c| matches!(c, EditorCommand::OverlayFace { face, .. } if face.starts_with("welcome-rule-")))
            .count();
        assert_eq!(rule_overlays, 9, "expected 9-stop gradient accent rule");

        let icon_count = out
            .commands
            .iter()
            .filter(|c| matches!(c, EditorCommand::AddLineIcon(_, _, _, _)))
            .count();
        assert!(
            icon_count >= 4,
            "expected bundled SVG icons on Getting Started card rows, got {icon_count}"
        );

        // In a 120-column pane, the logo sits to the LEFT of the two stacked
        // cards: lines containing `╭`/`│`/`╰` start with logo/gutter prefix
        // (`(120 - 90) / 2 + 27 + 5 = 47` chars before the card's `╭`/`│`/`╰`),
        // and the tutorial row shares its line with the gradient logo.
        let card_lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains('╭') || l.contains('│') || l.contains('╰'))
            .collect();
        assert!(!card_lines.is_empty());
        let expected_card_col = (120 - (27 + 5 + 58)) / 2 + 27 + 5;
        for line in &card_lines {
            let card_start_byte = line
                .find(['╭', '│', '╰'])
                .expect("card border char must exist");
            let card_col = line[..card_start_byte].chars().count();
            assert_eq!(
                card_col, expected_card_col,
                "misaligned card line: {line:?}"
            );
            let card_width = line[card_start_byte..].chars().count();
            assert_eq!(card_width, 58, "broken card width ({card_width}): {line:?}");
        }
        let tut_wide_idx = text
            .lines()
            .position(|l| l.contains("[emacs]") && l.contains("[vim]") && l.contains("[helix]"))
            .expect("tutorial row must be present in wide layout");
        let tut_wide_line = text.lines().nth(tut_wide_idx).unwrap();
        assert!(
            tut_wide_line.contains('█'),
            "logo should sit on the left of the Getting Started card in wide layout: {tut_wide_line:?}"
        );
        // Clicking [emacs]/[vim]/[helix] in the side-by-side layout must account
        // for the multi-byte quadrant-block logo prefix on the same line.
        for (needle, expected_heading) in
            [("[emacs]", "EMACS"), ("[vim]", "VIM"), ("[helix]", "HELIX")]
        {
            let byte_col = tut_wide_line.find(needle).unwrap();
            let act_out = engine
                .eval(&format!(
                    "(let ((a (welcome-action-at {tut_wide_idx} {byte_col}))) (if a (begin (a) \"ran\") \"none\"))"
                ))
                .expect("welcome-action-at eval (wide)");
            assert_eq!(
                act_out.value.as_deref(),
                Some("\"ran\""),
                "expected clickable action for {needle} in wide layout"
            );
            assert!(
                act_out.commands.iter().any(|c| matches!(
                    c,
                    EditorCommand::AppendToBuffer { name, text }
                        if name.contains("TUTORIAL") && text.contains(expected_heading)
                )),
                "clicking {needle} in wide layout should open {expected_heading} tutorial: {:?}",
                act_out.commands
            );
        }

        // Narrow pane fallback (< 94 cols): logo stacks cleanly centered ABOVE
        // the two cards on resize.
        engine.set_snapshot(EditorSnapshot {
            name: "*welcome*".to_string(),
            directory: "/tmp/proj".to_string(),
            viewport_cols: 80,
            viewport_rows: 36,
            ..EditorSnapshot::default()
        });
        let resized = engine
            .eval("(welcome-on-resize)")
            .expect("welcome-on-resize should succeed");
        let resized_text = resized
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::RenderBuffer { name, text, .. } if name == "*welcome*" => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .expect("welcome-on-resize must re-render *welcome*");
        let first_card = resized_text
            .lines()
            .find(|l| l.trim_start().starts_with('╭'))
            .unwrap();
        assert_eq!(
            first_card.chars().take_while(|&c| c == ' ').count(),
            (80 - 58) / 2
        );
        assert!(
            !first_card.contains('█'),
            "narrow fallback should stack logo above cards: {first_card:?}"
        );

        // Tutorial [emacs] / [vim] / [helix] click targets also resolve cleanly
        // in the stacked narrow layout.
        let tut_line_idx = resized_text
            .lines()
            .position(|l| l.contains("[emacs]") && l.contains("[vim]") && l.contains("[helix]"))
            .expect("tutorial row must be present");
        let tut_line = resized_text.lines().nth(tut_line_idx).unwrap();
        for (needle, expected_heading) in
            [("[emacs]", "EMACS"), ("[vim]", "VIM"), ("[helix]", "HELIX")]
        {
            let byte_col = tut_line.find(needle).unwrap();
            let act_out = engine
                .eval(&format!(
                    "(let ((a (welcome-action-at {tut_line_idx} {byte_col}))) (if a (begin (a) \"ran\") \"none\"))"
                ))
                .expect("welcome-action-at eval");
            assert_eq!(
                act_out.value.as_deref(),
                Some("\"ran\""),
                "expected clickable action for {needle}"
            );
            assert!(
                act_out.commands.iter().any(|c| matches!(
                    c,
                    EditorCommand::AppendToBuffer { name, text }
                        if name.contains("TUTORIAL") && text.contains(expected_heading)
                )),
                "clicking {needle} should open {expected_heading} tutorial: {:?}",
                act_out.commands
            );
        }
    }

    #[test]
    fn welcome_startup_prefs_toggle_and_default_buffer_picker() {
        let (engine, _rx) = engine();
        engine.set_snapshot(EditorSnapshot {
            name: "*welcome*".to_string(),
            directory: "/tmp/proj".to_string(),
            viewport_cols: 120,
            viewport_rows: 46,
            ..EditorSnapshot::default()
        });

        let out = engine.eval("(welcome)").expect("(welcome) should succeed");
        let text = out
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::RenderBuffer { name, text, .. } if name == "*welcome*" => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .expect("(welcome) must render *welcome*");

        // Wide layout (>= 83 cols): toggle and default-buffer picker share one centered line.
        let prefs_idx = text
            .lines()
            .position(|l| l.contains("[✓] Show welcome on startup") && l.contains("Default:"))
            .expect("wide layout should render startup toggle and default picker on one line");
        let prefs_line = text.lines().nth(prefs_idx).unwrap();
        assert!(
            text.contains("q for empty buffer"),
            "footer should reflect configured startup-buffer: {text:?}"
        );

        // Active pill `[empty]` receives `welcome-section` face while inactive pills get `comment`.
        let empty_byte = text.find("[empty]").unwrap();
        let term_byte = text.find("[term]").unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::OverlayFace { start, end, face }
                    if *start == empty_byte && *end == empty_byte + "[empty]".len() && face == "welcome-section"
            )),
            "active [empty] pill should be highlighted with welcome-section face"
        );
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::OverlayFace { start, end, face }
                    if *start == term_byte && *end == term_byte + "[term]".len() && face == "comment"
            )),
            "inactive [term] pill should use comment face"
        );

        // Clicking `[✓] Show welcome on startup` saves `show-welcome-screen` = #f.
        let toggle_col = prefs_line.find("Show welcome").unwrap();
        let toggle_out = engine
            .eval(&format!(
                "(let ((a (welcome-action-at {prefs_idx} {toggle_col}))) (if a (begin (a) \"ran\") \"none\"))"
            ))
            .unwrap();
        assert_eq!(toggle_out.value.as_deref(), Some("\"ran\""));
        assert!(
            toggle_out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::SaveOption(k, OptionValue::Bool(false))
                    if k == "show-welcome-screen"
            )),
            "clicking startup toggle should emit SaveOption(show-welcome-screen, false): {:?}",
            toggle_out.commands
        );

        // Clicking the `·` separator between toggle and picker does nothing.
        let sep_col = prefs_line.find('·').unwrap();
        let sep_out = engine
            .eval(&format!(
                "(if (welcome-action-at {prefs_idx} {sep_col}) \"ran\" \"none\")"
            ))
            .unwrap();
        assert_eq!(sep_out.value.as_deref(), Some("\"none\""));

        // Clicking each default-buffer pill persists its `startup-buffer` option value.
        for (pill, expected_val) in [
            ("[empty]", "empty"),
            ("[term]", "terminal"),
            ("[writer]", "prose"),
            ("[scratch]", "scratch"),
        ] {
            let col = prefs_line.find(pill).unwrap();
            let act_out = engine
                .eval(&format!(
                    "(let ((a (welcome-action-at {prefs_idx} {col}))) (if a (begin (a) \"ran\") \"none\"))"
                ))
                .unwrap();
            assert_eq!(
                act_out.value.as_deref(),
                Some("\"ran\""),
                "expected clickable action for {pill}"
            );
            assert!(
                act_out.commands.iter().any(|c| matches!(
                    c,
                    EditorCommand::SaveOption(k, OptionValue::Str(v))
                        if k == "startup-buffer" && v == expected_val
                )),
                "clicking {pill} should save startup-buffer={expected_val:?}: {:?}",
                act_out.commands
            );
        }

        // Narrow pane (< 83 cols) with `show-welcome-screen = #f` and `startup-buffer = "prose"`:
        // wraps onto two centered lines, shows `[ ]`, and clicking re-enables welcome.
        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(false)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("prose".to_string()),
            ),
        ]));
        engine.set_snapshot(EditorSnapshot {
            name: "*welcome*".to_string(),
            directory: "/tmp/proj".to_string(),
            viewport_cols: 80,
            viewport_rows: 36,
            ..EditorSnapshot::default()
        });
        let narrow = engine.eval("(welcome)").unwrap();
        let narrow_text = narrow
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::RenderBuffer { name, text, .. } if name == "*welcome*" => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .unwrap();
        let toggle_idx = narrow_text
            .lines()
            .position(|l| l.contains("[ ] Show welcome on startup"))
            .expect("narrow layout should show unchecked startup toggle on its own line");
        let picker_idx = narrow_text
            .lines()
            .position(|l| l.contains("Default:") && l.contains("[writer]"))
            .expect("narrow layout should show default picker on its own line");
        assert_eq!(picker_idx, toggle_idx + 1);
        assert!(
            narrow_text.contains("q for Writer"),
            "footer should reflect Writer startup-buffer: {narrow_text:?}"
        );

        let reenable = engine
            .eval(&format!(
                "(let ((a (welcome-action-at {toggle_idx} 0))) (if a (begin (a) \"ran\") \"none\"))"
            ))
            .unwrap();
        assert_eq!(reenable.value.as_deref(), Some("\"ran\""));
        assert!(
            reenable.commands.iter().any(|c| matches!(
                c,
                EditorCommand::SaveOption(k, OptionValue::Bool(true))
                    if k == "show-welcome-screen"
            )),
            "clicking unchecked toggle should re-enable show-welcome-screen: {:?}",
            reenable.commands
        );

        // `welcome-dismiss` (`q`) opens the configured `startup-buffer` and kills `*welcome*`.
        let dismiss_prose = engine.eval("(welcome-dismiss)").unwrap();
        assert!(
            dismiss_prose
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::KillBufferNamed(n) if n == "*welcome*"))
                && dismiss_prose.commands.iter().any(|c| matches!(
                    c,
                    EditorCommand::Prose(crate::prose::cmd::ProseCmd::NewEmpty)
                )),
            "welcome-dismiss with prose should open Writer and kill *welcome*: {:?}",
            dismiss_prose.commands
        );

        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(true)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("terminal".to_string()),
            ),
        ]));
        let dismiss_term = engine.eval("(welcome-dismiss)").unwrap();
        assert!(
            dismiss_term
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::MakeTerminal(a) if a.name.is_empty())),
            "welcome-dismiss with terminal should spawn an auto-named terminal: {:?}",
            dismiss_term.commands
        );

        engine.set_options(std::collections::HashMap::from([
            ("show-welcome-screen".to_string(), OptionValue::Bool(true)),
            (
                "startup-buffer".to_string(),
                OptionValue::Str("scratch".to_string()),
            ),
        ]));
        let dismiss_scratch = engine.eval("(welcome-dismiss)").unwrap();
        assert!(
            dismiss_scratch
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SwitchToBufferNamed(n) if n == "*scratch*")),
            "welcome-dismiss with scratch should switch to *scratch*: {:?}",
            dismiss_scratch.commands
        );
    }

    #[test]
    fn list_buffers_and_ibuffer_group_by_tab_group_with_indented_buffers() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).expect("startup script failed");
        }
        engine.set_buffer_names(vec![
            "main.rs".into(),
            "panes.rs".into(),
            "notes.md".into(),
            "*scratch*".into(),
        ]);
        engine.set_tab_groups(vec![
            TabGroupSnap {
                id: 1,
                label: "macros".into(),
                active: false,
                buffers: vec!["main.rs".into(), "panes.rs".into()],
            },
            TabGroupSnap {
                id: 2,
                label: "notes.md".into(),
                active: true,
                buffers: vec!["notes.md".into()],
            },
        ]);

        // 1. `(tab-groups)`, `(current-tab-group)`, and `(buffer-tab-group)` expose live groups.
        assert_eq!(
            engine
                .eval(r#"(buffer-tab-group "panes.rs")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            engine
                .eval(r#"(buffer-tab-group "notes.md")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            engine
                .eval(r#"(buffer-tab-group "*scratch*")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("#f")
        );

        // 2. `(list-buffers)` builds one Helm source per tab group (carrying its
        //    tab_group_id) plus "Other Buffers" for unattached buffers.
        let out = engine.eval("(list-buffers)").unwrap();
        let specs = match out.commands.as_slice() {
            [EditorCommand::Helm(specs)] => specs,
            other => panic!("expected Helm command from list-buffers, got {other:?}"),
        };
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].name, "macros");
        assert_eq!(specs[0].tab_group_id, Some(1));
        assert_eq!(specs[1].name, "notes.md (active)");
        assert_eq!(specs[1].tab_group_id, Some(2));
        assert_eq!(specs[2].name, "Other Buffers");
        assert_eq!(specs[2].tab_group_id, None);

        // 3. `(ibuffer)` renders tab group names unindented above 2-space-indented
        //    buffer names, with header faces on group rows.
        let ibuf = engine.eval("(ibuffer)").unwrap();
        let (text, faces) = ibuf
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::RenderBuffer {
                    name,
                    text,
                    line_faces,
                    ..
                } if name == "*Ibuffer*" => Some((text.clone(), line_faces.clone())),
                _ => None,
            })
            .expect("ibuffer should render *Ibuffer*");
        let lines: Vec<&str> = text.lines().collect();
        // Line 0: table header; Line 1: macros; Line 2: "  main.rs"; Line 3: "  panes.rs";
        // Line 4: notes.md; Line 5: "  notes.md"; Line 6: Other Buffers; Line 7: "  *scratch*".
        assert!(lines[1].starts_with("macros"), "line 1: {}", lines[1]);
        assert!(lines[2].starts_with("  main.rs"), "line 2: {}", lines[2]);
        assert!(lines[3].starts_with("  panes.rs"), "line 3: {}", lines[3]);
        assert!(lines[4].starts_with("notes.md"), "line 4: {}", lines[4]);
        assert!(lines[5].starts_with("  notes.md"), "line 5: {}", lines[5]);
        assert!(
            lines[6].starts_with("Other Buffers"),
            "line 6: {}",
            lines[6]
        );
        assert!(lines[7].starts_with("  *scratch*"), "line 7: {}", lines[7]);
        assert!(faces.contains(&(1, "tabulated-header".to_string())));
        assert!(faces.contains(&(4, "tabulated-header".to_string())));
        assert!(faces.contains(&(6, "tabulated-header".to_string())));

        // 4. RET on an indented buffer row in another tab group emits SwitchToBufferInTabGroup.
        engine.set_snapshot(EditorSnapshot {
            name: "*Ibuffer*".into(),
            line: 2, // "  main.rs" under tab group 1
            ..EditorSnapshot::default()
        });
        let visit_buf = engine.eval("(tabulated-visit)").unwrap();
        assert!(
            matches!(
                visit_buf.commands.as_slice(),
                [EditorCommand::SwitchToBufferInTabGroup { tab_group_id: 1, name }]
                if name == "main.rs"
            ),
            "expected SwitchToBufferInTabGroup(1, main.rs), got {:?}",
            visit_buf.commands
        );

        // 5. RET on a tab group header row emits SwitchTabGroup.
        engine.set_snapshot(EditorSnapshot {
            name: "*Ibuffer*".into(),
            line: 1, // "macros" header
            ..EditorSnapshot::default()
        });
        let visit_group = engine.eval("(tabulated-visit)").unwrap();
        assert!(
            matches!(
                visit_group.commands.as_slice(),
                [EditorCommand::SwitchTabGroup(1)]
            ),
            "expected SwitchTabGroup(1), got {:?}",
            visit_group.commands
        );

        // 6. `d` on an indented buffer row kills the real buffer name (unindented).
        engine.set_snapshot(EditorSnapshot {
            name: "*Ibuffer*".into(),
            line: 3, // "  panes.rs"
            ..EditorSnapshot::default()
        });
        let kill_out = engine.eval("(ibuffer-kill)").unwrap();
        assert!(
            kill_out
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::KillBufferNamed(n) if n == "panes.rs")),
            "expected KillBufferNamed(panes.rs), got {:?}",
            kill_out.commands
        );
    }

    #[test]
    fn tab_group_aware_sidebar_desktop_pickers_commands_and_registers() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).expect("startup script failed");
        }
        engine.set_buffer_names(vec![
            "main.rs".into(),
            "notes.md".into(),
            "*dired-sidebar*".into(),
        ]);
        engine.set_tab_groups(vec![
            TabGroupSnap {
                id: 1,
                label: "macros".into(),
                active: false,
                buffers: vec!["main.rs".into(), "*dired-sidebar*".into()],
            },
            TabGroupSnap {
                id: 2,
                label: "notes.md".into(),
                active: true,
                buffers: vec!["notes.md".into()],
            },
        ]);

        // 1. `dired-sidebar`: pane id 0 exists in Tab Group 2, but it shows `notes.md`,
        //    NOT `*dired-sidebar*`. `dired-sidebar-live?` must be #f so invoking
        //    `dired-sidebar` splits instead of overwriting `notes.md`.
        engine.eval("(set! *dired-sidebar-window* 0)").unwrap();
        engine.set_snapshot(EditorSnapshot {
            name: "notes.md".into(),
            windows: vec![0],
            selected_window: 0,
            window_buffers: vec![(0, "notes.md".into())],
            ..Default::default()
        });
        assert_eq!(
            engine
                .eval("(dired-sidebar-live?)")
                .unwrap()
                .value
                .as_deref(),
            Some("#f")
        );

        // 2. Interactive tab-group commands exist and `tab-group-switch` opens a Helm picker.
        let sw = engine.eval("(tab-group-switch)").unwrap();
        assert!(
            matches!(sw.commands.as_slice(), [EditorCommand::Helm(s)] if s[0].name == "Tab Groups")
        );
        let jump_tg = engine
            .eval(r#"(helm--switch-tab-group-by-label "macros")"#)
            .unwrap();
        assert!(matches!(
            jump_tg.commands.as_slice(),
            [EditorCommand::SwitchTabGroup(1)]
        ));
        for (cmd, expected) in [
            ("(tab-group-new)", EditorCommand::NewTabGroup),
            ("(tab-group-close)", EditorCommand::CloseTabGroup),
            ("(tab-group-next)", EditorCommand::NextTabGroup),
            ("(tab-group-previous)", EditorCommand::PreviousTabGroup),
        ] {
            let out = engine.eval(cmd).unwrap();
            assert_eq!(
                std::mem::discriminant(&out.commands[0]),
                std::mem::discriminant(&expected),
                "command {cmd}: {:?}",
                out.commands
            );
        }

        // 3. Other buffer pickers (`C-x 4 b`, `C-x 4 C-o`, `ediff-buffers`,
        //    `multiplexer-share-buffer`) group by tab group via Helm.
        for call in [
            "(switch-to-buffer-other-window)",
            "(display-buffer)",
            "(ediff-buffers)",
            "(multiplexer-share-buffer)",
            "(multiplexer-hide-buffer)",
        ] {
            let out = engine.eval(call).unwrap();
            match out.commands.as_slice() {
                [EditorCommand::Helm(specs)] => {
                    assert_eq!(specs[0].name, "macros", "{call}");
                    assert_eq!(specs[1].name, "notes.md (active)", "{call}");
                }
                other => panic!("{call} should open tab-grouped Helm, got {other:?}"),
            }
        }

        // 4. Window configuration register records tab group id and switches back on jump.
        let layout = LayoutSpec::Leaf {
            buffer: "notes.md".into(),
            path: "/tmp/notes.md".into(),
            point: 5,
            selected: true,
        };
        engine.set_session(SessionState {
            layout: Some(layout.clone()),
            ..Default::default()
        });
        engine
            .eval(r#"(set! *reg-window-target* "w") (reg--window-save)"#)
            .unwrap();
        let jump = engine.eval(r#"(jump-to-register-finish "w")"#).unwrap();
        assert!(
            matches!(
                jump.commands.as_slice(),
                [
                    EditorCommand::SwitchTabGroup(2),
                    EditorCommand::SetWindowLayout(_)
                ]
            ),
            "expected SwitchTabGroup(2) then SetWindowLayout, got {:?}",
            jump.commands
        );

        // 5. Desktop serialize/parse/restore preserves multiple tab groups.
        let dir = TempDir::new("desktop-tab-groups");
        let f1 = dir.join("a.rs");
        let f2 = dir.join("b.rs");
        std::fs::write(&f1, "a\n").unwrap();
        std::fs::write(&f2, "b\n").unwrap();
        let f1_s = f1.to_string_lossy().into_owned();
        let f2_s = f2.to_string_lossy().into_owned();
        let l1 = LayoutSpec::Leaf {
            buffer: "a.rs".into(),
            path: f1_s.clone(),
            point: 1,
            selected: true,
        };
        let l2 = LayoutSpec::Leaf {
            buffer: "b.rs".into(),
            path: f2_s.clone(),
            point: 2,
            selected: true,
        };
        engine.set_session(SessionState {
            file_buffers: vec![(f1_s, 1), (f2_s, 2)],
            layout: Some(l2.clone()),
            tab_group_layouts: vec![(false, l1.clone()), (true, l2.clone())],
            ..Default::default()
        });
        let restored = engine
            .eval(
                "(desktop-restore (desktop-parse (desktop-serialize (session-file-buffers) \
                 (window-layout) #f (tab-group-layouts))))",
            )
            .unwrap();
        assert!(
            restored.commands.iter().any(|c| matches!(
                c,
                EditorCommand::SetTabGroupLayouts(gs)
                    if gs.len() == 2 && !gs[0].0 && gs[1].0 && gs[0].1 == l1 && gs[1].1 == l2
            )),
            "expected SetTabGroupLayouts with 2 groups, got {:?}",
            restored.commands
        );
    }
}
