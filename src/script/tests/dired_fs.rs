use super::*;

mod revert_cmd {
    use super::*;
    #[test]
    fn revert_buffer_is_a_builtin_command() {
        let (engine, _rx) = ScriptEngine::new();
        // Nullary builtin → in command-list → M-x discoverable.
        assert_eq!(
            engine
                .eval(r#"(if (member "revert-buffer" (command-list)) "y" "n")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("\"y\"")
        );
        // And it enqueues the RevertBuffer command.
        assert!(matches!(
            engine.eval("(revert-buffer)").unwrap().commands.as_slice(),
            [EditorCommand::RevertBuffer]
        ));
    }

    #[test]
    fn macros_steel_mode_is_a_builtin_command() {
        let (engine, _rx) = ScriptEngine::new();
        // Nullary builtin → in command-list → M-x discoverable, so you can switch
        // any .scm buffer into the editor-aware mode by hand.
        assert_eq!(
            engine
                .eval(r#"(if (member "macros-steel-mode" (command-list)) "y" "n")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("\"y\"")
        );
        assert!(matches!(
            engine
                .eval("(macros-steel-mode)")
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::EnterMacrosSteel]
        ));
    }
}

mod fs_watch_lib {
    use super::*;

    /// The watch primitives and the sidebar auto-refresh path: `watch-directories`
    /// and `render-buffer-quiet` map to their commands, and the dired-sidebar/dired
    /// FS hooks render *quietly* (no focus-stealing switch) while re-declaring the
    /// directory set they want watched.
    #[test]
    fn watch_primitives_and_quiet_refresh() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

        // The hook handlers exist and are wired to `directory-changed-hook`.
        assert_eq!(
            v("(if (procedure? dired-sidebar-on-fs-change) \"y\" \"n\")"),
            "\"y\""
        );
        assert_eq!(
            v("(if (procedure? dired-on-fs-change) \"y\" \"n\")"),
            "\"y\""
        );

        // `(watch-directories owner dirs)` carries the owner + the full dir list.
        let cmds = engine
            .eval(r#"(watch-directories "dired-sidebar" (list "/a" "/b"))"#)
            .unwrap()
            .commands;
        match cmds.as_slice() {
            [EditorCommand::WatchDirectories(owner, dirs)] => {
                assert_eq!(owner, "dired-sidebar");
                assert_eq!(dirs, &vec!["/a".to_string(), "/b".to_string()]);
            }
            other => panic!("expected one WatchDirectories, got {other:?}"),
        }

        // `watch-tree` maps to the recursive variant.
        let cmds = engine
            .eval(r#"(watch-tree "magit" (list "/repo"))"#)
            .unwrap()
            .commands;
        assert!(
            matches!(
                cmds.as_slice(),
                [EditorCommand::WatchTree(owner, dirs)] if owner == "magit" && dirs == &vec!["/repo".to_string()]
            ),
            "watch-tree → WatchTree command"
        );

        // `render-buffer-quiet` is its own command (never the focus-stealing one).
        let cmds = engine
            .eval(r#"(render-buffer-quiet "*x*" "m" "hi" '())"#)
            .unwrap()
            .commands;
        assert!(matches!(
            cmds.as_slice(),
            [EditorCommand::RenderBuffer { name, quiet: true, .. }] if name == "*x*"
        ));

        // A dired-sidebar auto-refresh renders quietly and re-declares its watch
        // set (root + expanded dirs) for the "dired-sidebar" owner.
        let cmds = engine
            .eval(
                r#"(begin
                     (set! *dired-sidebar-root* ".")
                     (set! *dired-sidebar-expanded* '())
                     (set! *dired-sidebar-quiet* #t)
                     (dired-sidebar-render))"#,
            )
            .unwrap()
            .commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::RenderBuffer { name, quiet: true, .. } if name == "*dired-sidebar*")),
            "quiet dired-sidebar refresh must use render-buffer-quiet"
        );
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditorCommand::WatchDirectories(owner, dirs) if owner == "dired-sidebar" && dirs == &vec![".".to_string()]
            )),
            "dired-sidebar render must re-declare its watched dirs"
        );

        // The interactive (non-quiet) path still uses the focus-switching render.
        let cmds = engine
            .eval(r#"(begin (set! *dired-sidebar-quiet* #f) (dired-sidebar-render))"#)
            .unwrap()
            .commands;
        assert!(
            cmds.iter().any(
                |c| matches!(c, EditorCommand::RenderBuffer { name, .. } if name == "*dired-sidebar*")
            ),
            "interactive dired-sidebar refresh keeps the switching render-buffer"
        );
    }
}

mod dired_subtree_lib {
    use super::*;
    #[test]
    fn loads_and_maps_icons() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        assert_eq!(v(r#"(dired-subtree-icon "main.rs")"#), "\"file-code\"");
        assert_eq!(v(r#"(dired-subtree-icon "Cargo.toml")"#), "\"settings-2\"");
        assert_eq!(v(r#"(dired-subtree-icon "data.json")"#), "\"braces\"");
        assert_eq!(v(r#"(dired-subtree-icon "logo.png")"#), "\"image\"");
        assert_eq!(v(r#"(dired-subtree-icon "README.md")"#), "\"file-text\"");
        assert_eq!(v(r#"(dired-subtree-icon "notes")"#), "\"file\"");
        assert_eq!(v(r#"(strip-trailing-slash "/a/b/")"#), "\"/a/b\"");
        // Reveal: ancestors of a file from just inside the root down to its parent,
        // ordered root-first so they expand top-down.
        assert_eq!(
            v(r#"(dired-subtree-ancestors "/a" "/a/b/c/f.rs")"#),
            "(\"/a/b\" \"/a/b/c\")"
        );
        // A file directly in the root has no intermediate dirs to open.
        assert_eq!(v(r#"(dired-subtree-ancestors "/a" "/a/f.rs")"#), "()");
        // A file outside the root reveals nothing.
        assert_eq!(v(r#"(dired-subtree-ancestors "/a" "/x/y/f.rs")"#), "()");
        // A sibling whose name merely prefixes the root must not count as inside it.
        assert_eq!(v(r#"(dired-subtree-ancestors "/a" "/ab/f.rs")"#), "()");
        // dired-sidebar is the bundled file-tree command.
        assert_eq!(
            v(r#"(if (member "dired-sidebar" *interactive-commands*) "y" "n")"#),
            "\"y\""
        );
        // Indent rails: two columns ("│ ") per depth below the top level.
        assert_eq!(v(r"(dired-subtree-rails 0)"), "\"\"");
        assert_eq!(v(r"(dired-subtree-rails 2)"), "\"│ │ \"");
        // Whole-line faces reuse theme faces so colors track the active theme:
        // dotfiles and gitignored paths dim to comment; everything else —
        // directories included — keeps the default foreground (#f).
        assert_eq!(v(r#"(dired-subtree-face ".git" #f)"#), "\"comment\"");
        assert_eq!(v(r#"(dired-subtree-face "target" #t)"#), "\"comment\"");
        assert_eq!(v(r#"(if (dired-subtree-face "src" #f) "y" "n")"#), "\"n\"");
        // The crate's own target/ is gitignored, src/ is not.
        assert_eq!(
            v(
                r#"(let ((ig (dired-subtree-ignored "." (list "./target/" "./src/"))))
                   (list (hash-contains? ig "./target") (hash-contains? ig "./src")))"#
            ),
            "(#t #f)"
        );
        // Outside any listed paths git isn't consulted at all.
        assert_eq!(v(r#"(hash-length (dired-subtree-ignored "." '()))"#), "0");

        // The pure builder lists a real directory (the crate root): more than one
        // row (root + children), and the entry map resolves the root at line 0.
        assert_eq!(
            v(r#"(let ((b (dired-subtree-build "." '() '())))
                   (if (> (length (nth b 0)) 1) "y" "n"))"#),
            "\"y\""
        );
        assert_eq!(
            v(r#"(let ((b (dired-subtree-build "." '() '())))
                   (if (dired-subtree-entry-at (nth b 1) 0) "y" "n"))"#),
            "\"y\""
        );
        // The root's own row is omitted: the first row is a top-level child
        // (dirs sort first, so the crate's first directory), with no mark
        // gutter and no rails — just the 5 reserved chevron+icon columns.
        assert_eq!(
            v(r#"(let* ((b (dired-subtree-build "." '() '()))
                        (row (car (nth b 0))))
                   (list (starts-with? row "     ")
                         (starts-with? row "      ")
                         (car (cdr (dired-subtree-entry-at (nth b 1) 0)))))"#),
            "(#t #f #t)"
        );
        // A top-level dir row carries a chevron at byte 0 and an accent folder
        // icon after it, with no line face (the name keeps the foreground);
        // gitignored target/ dims its whole line, and its icon follows the line.
        // `row` → (icons-without-line-number line-face-or-#f) for PATH's row.
        let row = |path: &str| {
            v(&format!(
                r#"(let* ((b (dired-subtree-build "." '() '()))
                          (line (car (car (filter (lambda (e) (equal? (nth e 1) "{path}"))
                                                  (nth b 1)))))
                          (f (assoc line (nth b 3))))
                     (list (map cdr (filter (lambda (ic) (= (car ic) line)) (nth b 2)))
                           (if f (nth f 1) #f)))"#
            ))
        };
        assert_eq!(
            row("./src/"),
            r#"(((0 "chevron-right" "comment") (2 "folder" "keyword")) #f)"#
        );
        assert_eq!(
            row("./target/"),
            r#"(((0 "chevron-right" "comment") (2 "folder" "")) "comment")"#
        );
        assert_eq!(row("./Cargo.toml"), r#"(((2 "settings-2" "")) #f)"#);
        // Marking a row's path (taken from the entry map) re-renders that row
        // with the "D " gutter and gives every other row a blank one.
        assert_eq!(
            v(r#"(let* ((b (dired-subtree-build "." '() '()))
                        (p (car (dired-subtree-entry-at (nth b 1) 1)))
                        (m (dired-subtree-build "." '() (list p))))
                   (list (starts-with? (nth (nth m 0) 1) "D ")
                         (starts-with? (nth (nth m 0) 0) "       ")))"#),
            "(#t #t)"
        );
    }

    /// The evil/helix overlays give the sidebar top/bottom motions (`g g`,
    /// `G`, helix `g e`) WITHOUT touching its Emacs-default keymap: `g`
    /// becomes a prefix only under a modal mode, refresh moves to `g r` there,
    /// and with modal off the base single-`g` refresh is untouched (M-< / M->
    /// fall through to fundamental, so they need no binding here).
    #[test]
    fn sidebar_modal_overlay_motions() {
        let (engine, _rx) = ScriptEngine::new();
        let mut cmds = Vec::new();
        for src in crate::runtime::script_with_deps("dired-sidebar") {
            cmds.extend(engine.eval(src).unwrap().commands);
        }
        let bound = |mode: &str, key: &str, cmd: &str| {
            cmds.iter().any(|c| {
                matches!(c, EditorCommand::DefineKey(m, s, x)
                if m == mode && s == key && x == cmd)
            })
        };
        for prefix in ["evil-normal:", "helix-normal:"] {
            let km = format!("{prefix}dired-sidebar-mode");
            assert!(bound(&km, "g g", "evil-goto-first-line"));
            assert!(bound(&km, "shift-g", "evil-goto-last-line"));
            assert!(bound(&km, "g r", "dired-sidebar-refresh"));
        }
        assert!(bound(
            "helix-normal:dired-sidebar-mode",
            "g e",
            "evil-goto-last-line"
        ));
        assert!(bound("dired-sidebar-mode", "g", "dired-sidebar-refresh"));
    }

    /// Global defaults cover Emacs (`C-x C-d` + legacy `C-c t`) and Zed/VS Code
    /// (`S-cmd-e`/`C-S-e` to open/focus, `cmd-b`/`C-S-b` to toggle), and
    /// `dired-sidebar-toggle` opens when hidden and closes (clearing its FS
    /// watch and killing `*dired-sidebar*` + its pane) when visible.
    #[test]
    fn sidebar_default_keybindings_and_toggle() {
        let (engine, _rx) = ScriptEngine::new();
        let mut cmds = Vec::new();
        for src in crate::runtime::script_with_deps("dired-sidebar") {
            cmds.extend(engine.eval(src).unwrap().commands);
        }
        let bound = |key: &str, cmd: &str| {
            cmds.iter().any(|c| {
                matches!(c, EditorCommand::DefineKey(m, s, x)
                if m == "fundamental" && s == key && x == cmd)
            })
        };
        for key in ["ctrl-x ctrl-d", "ctrl-c t"] {
            assert!(bound(key, "dired-sidebar"), "missing binding for {key}");
        }
        for key in ["shift-cmd-e", "ctrl-shift-e"] {
            assert!(bound(key, "file-explorer"), "missing binding for {key}");
        }
        for key in ["cmd-b", "ctrl-shift-b"] {
            assert!(
                bound(key, "file-explorer-toggle"),
                "missing binding for {key}"
            );
        }
        // Default `file-explorer` dispatches to the native GPUI sidebar;
        // setting `file-explorer` to `"dired-sidebar"` routes to dired-sidebar.
        let native_cmds = engine.eval("(file-explorer-toggle)").unwrap().commands;
        assert!(native_cmds.iter().any(|c| matches!(
            c,
            EditorCommand::FileExplorer(crate::workspace::FileExplorerCommand::Toggle)
        )));

        engine.set_buffer_names(vec!["main.rs".into()]);
        engine.set_snapshot(EditorSnapshot {
            name: "main.rs".into(),
            directory: ".".into(),
            windows: vec![0],
            selected_window: 0,
            window_buffers: vec![(0, "main.rs".into())],
            ..Default::default()
        });
        engine.set_options(std::collections::HashMap::from([(
            "file-explorer".to_string(),
            crate::settings::OptionValue::Str("dired-sidebar".to_string()),
        )]));
        let fallback_cmds = engine.eval("(file-explorer-toggle)").unwrap().commands;
        assert!(
            fallback_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowRightRatio(_))),
            "file-explorer=dired-sidebar must dispatch file-explorer-toggle to dired-sidebar"
        );
        engine.set_options(std::collections::HashMap::new());
        let registered = engine
            .eval(r#"(if (member "dired-sidebar-toggle" *interactive-commands*) "y" "n")"#)
            .unwrap()
            .value
            .unwrap();
        assert_eq!(registered, "\"y\"");

        // Closed in this tab group -> toggle opens the sidebar.
        engine.set_buffer_names(vec!["main.rs".into()]);
        engine.set_snapshot(EditorSnapshot {
            name: "main.rs".into(),
            directory: ".".into(),
            windows: vec![0],
            selected_window: 0,
            window_buffers: vec![(0, "main.rs".into())],
            ..Default::default()
        });
        let open_cmds = engine.eval("(dired-sidebar-toggle)").unwrap().commands;
        assert!(
            open_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::SplitWindowRightRatio(_))),
            "toggle when closed must open the sidebar"
        );
        assert!(
            open_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::RenderBuffer { name, .. } if name == "*dired-sidebar*")),
            "toggle when closed must render *dired-sidebar*"
        );

        // Visible in this tab group (even while another pane is focused) ->
        // toggle stops watching and closes `*dired-sidebar*` + its pane.
        engine.set_buffer_names(vec!["main.rs".into(), "*dired-sidebar*".into()]);
        engine.set_snapshot(EditorSnapshot {
            name: "main.rs".into(),
            directory: ".".into(),
            windows: vec![0, 1],
            selected_window: 1,
            window_buffers: vec![(0, "*dired-sidebar*".into()), (1, "main.rs".into())],
            ..Default::default()
        });
        let close_cmds = engine.eval("(dired-sidebar-toggle)").unwrap().commands;
        assert!(
            close_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::WatchDirectories(owner, dirs)
                if owner == "dired-sidebar" && dirs.is_empty()
            )),
            "toggle when open must clear directory watches"
        );
        assert!(
            close_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::KillBufferAndWindowNamed(name) if name == "*dired-sidebar*"
            )),
            "toggle when open must kill *dired-sidebar* and its pane"
        );
    }

    /// Opening `dired-sidebar` fresh from the leftmost pane hops to the split
    /// neighbor and back so `last_pane` points to the displaced origin pane;
    /// opening from another pane relies on `(select-window leftmost)` recording
    /// that pane as `last_pane` without hopping.
    #[test]
    fn sidebar_open_tracks_origin_pane_as_last_pane() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps("dired-sidebar") {
            engine.eval(src).unwrap();
        }
        engine.set_buffer_names(vec!["left.rs".into(), "right.rs".into()]);

        // Case 1: invoked from leftmost pane (0 == car(window-list)).
        engine.set_snapshot(EditorSnapshot {
            name: "left.rs".into(),
            directory: ".".into(),
            windows: vec![0, 1],
            selected_window: 0,
            window_buffers: vec![(0, "left.rs".into()), (1, "right.rs".into())],
            ..Default::default()
        });
        let from_left = engine.eval("(dired-sidebar)").unwrap().commands;
        let split_pos = from_left
            .iter()
            .position(|c| matches!(c, EditorCommand::SplitWindowRightRatio(_)))
            .expect("must split leftmost pane");
        let after_split = &from_left[split_pos + 1..];
        let ow_pos = after_split
            .iter()
            .position(|c| matches!(c, EditorCommand::OtherWindow))
            .expect("must hop to displaced neighbor when opened from leftmost pane");
        assert!(
            after_split[ow_pos + 1..]
                .iter()
                .any(|c| matches!(c, EditorCommand::SelectWindow(0))),
            "must select sidebar pane back after hopping to displaced neighbor"
        );

        // Case 2: invoked from non-leftmost pane (1 != car(window-list)).
        engine.set_snapshot(EditorSnapshot {
            name: "right.rs".into(),
            directory: ".".into(),
            windows: vec![0, 1],
            selected_window: 1,
            window_buffers: vec![(0, "left.rs".into()), (1, "right.rs".into())],
            ..Default::default()
        });
        let from_right = engine.eval("(dired-sidebar)").unwrap().commands;
        assert!(
            !from_right
                .iter()
                .any(|c| matches!(c, EditorCommand::OtherWindow)),
            "must not hop via other-window when opened from a non-leftmost pane"
        );
    }
}

mod dired_file_ops {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine
    }

    /// A fresh scratch directory (removed first if a previous run left it).
    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("macros-dired-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Typed targets resolve like the file prompt: relative names join the
    /// directory, absolute / `~/` / `//` paths shadow it; an existing directory
    /// target means "into it"; marks follow a renamed entry.
    #[test]
    fn targets_resolve_and_marks_follow_renames() {
        let engine = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        let home = std::env::var("HOME").unwrap();
        assert_eq!(v(r#"(dired-resolve "/a/b" "c.txt")"#), "\"/a/b/c.txt\"");
        assert_eq!(v(r#"(dired-resolve "/a/b/" "/tmp/x")"#), "\"/tmp/x\"");
        assert_eq!(
            v(r#"(dired-resolve "/a/b" "~/x")"#),
            format!("\"{home}/x\"")
        );
        let dir = scratch("dest");
        let d = dir.to_string_lossy();
        assert_eq!(
            v(&format!(r#"(dired-destination "/src/f.txt" "{d}")"#)),
            format!("\"{d}/f.txt\"")
        );
        assert_eq!(
            v(&format!(
                r#"(dired-destination "/src/f.txt" "{d}/new.txt")"#
            )),
            format!("\"{d}/new.txt\"")
        );
        assert_eq!(
            v(r#"(dired-retarget "/a/b.txt" "/a/b.txt" "/a/c.txt")"#),
            "\"/a/c.txt\""
        );
        assert_eq!(
            v(r#"(dired-retarget "/a/sub/" "/a/sub" "/a/new")"#),
            "\"/a/new/\""
        );
        assert_eq!(
            v(r#"(dired-retarget "/a/sub/f" "/a/sub/" "/a/new")"#),
            "\"/a/new/f\""
        );
        assert_eq!(
            v(r#"(dired-retarget "/a/subway" "/a/sub" "/a/new")"#),
            "\"/a/subway\""
        );
        engine
            .eval(r#"(begin (set! *dired-dir* "/nonexistent-dired/") (set! *dired-marks* (list "/nonexistent-dired/a.txt" "/nonexistent-dired/b")) (dired-moved "/nonexistent-dired/a.txt" "/nonexistent-dired/z.txt"))"#)
            .unwrap();
        assert_eq!(
            v("*dired-marks*"),
            r#"("/nonexistent-dired/z.txt" "/nonexistent-dired/b")"#
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rename moves the file and re-points its buffers; a failing one echoes
    /// the tool's error instead of claiming success; a clash asks first.
    #[test]
    fn moves_report_failures_and_confirm_overwrites() {
        let engine = engine();
        let dir = scratch("move");
        let d = dir.to_string_lossy().into_owned();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();

        let out = engine
            .eval(&format!(
                r#"(dired-move-file "{d}/a.txt" "{d}" "c.txt" (lambda (dest) dest))"#
            ))
            .unwrap();
        assert!(!dir.join("a.txt").exists() && dir.join("c.txt").exists());
        assert!(out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::RetargetFileBuffers(old, new)
                if *old == format!("{d}/a.txt") && *new == format!("{d}/c.txt")
        )));

        // Into a directory that doesn't exist: mv fails, and says so.
        let out = engine
            .eval(&format!(
                r#"(dired-move-file "{d}/c.txt" "{d}" "nope/x.txt" (lambda (dest) dest))"#
            ))
            .unwrap();
        assert!(dir.join("c.txt").exists());
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RetargetFileBuffers(..)))
        );
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m.starts_with("Renamed")))
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if !m.is_empty()))
        );

        // Onto an existing file: nothing moves until the user confirms.
        let out = engine
            .eval(&format!(
                r#"(dired-move-file "{d}/c.txt" "{d}" "b.txt" (lambda (dest) dest))"#
            ))
            .unwrap();
        assert!(dir.join("c.txt").exists());
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b");
        assert!(out.commands.iter().any(
            |c| matches!(c, EditorCommand::YesOrNo { prompt, .. } if prompt.contains("b.txt"))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `^` at the filesystem root stays at "/" instead of listing "".
    #[test]
    fn dired_up_stops_at_root() {
        let engine = engine();
        engine.eval(r#"(begin (dired-in "/") (dired-up))"#).unwrap();
        assert_eq!(engine.eval("*dired-dir*").unwrap().value.unwrap(), "\"/\"");
    }

    /// Both flat `dired-visit` and `dired-sidebar-visit` open files via
    /// `OpenFileFromExplorer` so they land as a primary buffer in a new tab
    /// group of their own.
    #[test]
    fn dired_visit_and_sidebar_visit_open_file_from_explorer() {
        let engine = engine();
        let out = engine
            .eval(
                r#"(begin
                     (set! *dired-entries* (list (cons 0 "/tmp/sample.rs")))
                     (dired-visit))"#,
            )
            .unwrap();
        assert!(
            matches!(
                out.commands.as_slice(),
                [EditorCommand::OpenFileFromExplorer(p)] if p == "/tmp/sample.rs"
            ),
            "expected OpenFileFromExplorer from dired-visit, got {:?}",
            out.commands
        );
        let sb_out = engine
            .eval(
                r#"(begin
                     (set! *dired-sidebar-entries* (list (list 0 "/tmp/sample.rs" #f)))
                     (dired-sidebar-visit))"#,
            )
            .unwrap();
        assert!(
            matches!(
                sb_out.commands.as_slice(),
                [EditorCommand::OpenFileFromExplorer(p)] if p == "/tmp/sample.rs"
            ),
            "expected OpenFileFromExplorer from dired-sidebar-visit, got {:?}",
            sb_out.commands
        );
    }

    /// Sidebar: collapsing a directory drops the marks it hides, and a rename
    /// carries marks and open subdirectories to the new name.
    #[test]
    fn sidebar_marks_follow_collapse_and_rename() {
        let engine = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(
                r#"(begin
                     (set! *dired-sidebar-root* "/nonexistent-sb")
                     (set! *dired-sidebar-expanded* (list "/nonexistent-sb/sub" "/nonexistent-sb/sub/deep"))
                     (set! *dired-sidebar-marks* (list "/nonexistent-sb/sub/a.txt" "/nonexistent-sb/b.txt"))
                     (dired-sidebar-moved "/nonexistent-sb/sub" "/nonexistent-sb/new"))"#,
            )
            .unwrap();
        assert_eq!(
            v("*dired-sidebar-expanded*"),
            r#"("/nonexistent-sb/new" "/nonexistent-sb/new/deep")"#
        );
        assert_eq!(
            v("*dired-sidebar-marks*"),
            r#"("/nonexistent-sb/new/a.txt" "/nonexistent-sb/b.txt")"#
        );
        // Point (line 0) on the open "new/" directory: RET collapses it.
        engine
            .eval(
                r#"(begin
                     (set! *dired-sidebar-entries* (list (list 0 "/nonexistent-sb/new/" #t)))
                     (dired-sidebar-visit))"#,
            )
            .unwrap();
        assert_eq!(v("*dired-sidebar-marks*"), r#"("/nonexistent-sb/b.txt")"#);
        assert_eq!(
            v("*dired-sidebar-expanded*"),
            r#"("/nonexistent-sb/new/deep")"#
        );
    }

    /// A symlinked directory in the tree must not abort `git check-ignore`
    /// (git refuses paths "beyond a symbolic link"), which used to un-dim
    /// every ignored entry.
    #[cfg(unix)]
    #[test]
    fn gitignore_dimming_survives_symlinked_dirs() {
        let engine = engine();
        let dir = scratch("ignore");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        if !git(&["init", "-q"]).status.success() {
            return; // no git here
        }
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::create_dir_all(dir.join("ignored")).unwrap();
        std::fs::create_dir_all(dir.join("real/deep")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let d = dir.to_string_lossy();
        let q = format!(
            r#"(let ((ig (dired-subtree-ignored "{d}" (list "{d}/ignored/" "{d}/link/" "{d}/link/deep/" "{d}/real/"))))
                 (list (hash-contains? ig "{d}/ignored") (hash-contains? ig "{d}/real")))"#
        );
        assert_eq!(engine.eval(&q).unwrap().value.unwrap(), "(#t #f)");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
