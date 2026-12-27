use futures::channel::mpsc::UnboundedReceiver;
use ropey::Rope;

use super::helpers::fresh_persistence_dir;
use super::*;

mod compile_lib {
    use super::*;

    fn engine() -> (ScriptEngine, UnboundedReceiver<ScriptOutcome>) {
        let (engine, rx) = ScriptEngine::new();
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
            .eval(include_str!("../../../scheme/shell.scm"))
            .unwrap();
        (engine, rx)
    }

    /// compile-run resolves its cwd via core.scm's `project-directory` (not
    /// `buffer-directory`), so it follows the selected project. Here we override
    /// `project-directory` before loading shell.scm so compile-run captures the
    /// override, proving the call site changed; the hook→perspective wiring is
    /// covered in perspectives_lib and by magit_and_project_scope_hooks_installed.
    #[test]
    fn compile_runs_in_project_directory() {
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
        // Override must precede shell.scm: compile-run resolves `project-directory`
        // at definition time (Steel free-identifier resolution).
        engine
            .eval(r#"(define (project-directory) "/w/proj")"#)
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/shell.scm"))
            .unwrap();
        let result = engine.eval(r#"(compile-run "make")"#).unwrap();
        let cd_in_proj = result.commands.iter().any(|c| match c {
            EditorCommand::MakeProcess(p) => {
                p.args.iter().any(|a| a.contains("/w/proj"))
                    && p.args.iter().any(|a| a.contains("make"))
            }
            _ => false,
        });
        assert!(
            cd_in_proj,
            "compile should cd into the project dir: {:?}",
            result.commands
        );
        assert_eq!(
            engine.eval("*compile-dir*").unwrap().value.as_deref(),
            Some("\"/w/proj\"")
        );
    }

    #[test]
    fn second_compile_prefills_last_command() {
        let (engine, _rx) = engine();
        // First run records the command.
        let result = engine.eval(r#"(compile-run "make test")"#).unwrap();
        assert!(
            result
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::MakeProcess { .. }))
        );
        assert_eq!(
            engine.eval("*compile-last*").unwrap().value.as_deref(),
            Some("\"make test\"")
        );
        // Invoking `compile` again should open the minibuffer pre-filled.
        match engine.eval("(compile)").unwrap().commands.as_slice() {
            [
                EditorCommand::ReadString {
                    initial, callback, ..
                },
            ] => {
                assert_eq!(
                    initial, "make test",
                    "second compile should pre-fill last cmd"
                );
                assert_eq!(callback, "compile-run");
            }
            other => panic!("expected ReadString, got {other:?}"),
        }
    }

    /// The error parser recognizes the common compiler/grep formats and falls
    /// through to #f on plain text.
    #[test]
    fn compile_match_formats() {
        let (engine, _rx) = engine();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        // rust/cargo `  --> path:line:col`
        assert_eq!(
            v(r#"(nth (compile-match "  --> src/main.rs:10:5") 0)"#),
            "\"src/main.rs\""
        );
        assert_eq!(
            v(r#"(nth (compile-match "  --> src/main.rs:10:5") 1)"#),
            "10"
        );
        // python traceback (no column → 1)
        assert_eq!(
            v(r#"(nth (compile-match "  File \"foo.py\", line 42, in main") 0)"#),
            "\"foo.py\""
        );
        assert_eq!(
            v(r#"(nth (compile-match "  File \"foo.py\", line 42, in main") 2)"#),
            "1"
        );
        // gcc/clang `path:line:col:`
        assert_eq!(
            v(r#"(nth (compile-match "src/x.c:3:9: error: oops") 1)"#),
            "3"
        );
        // grep -n `path:line:` (no column)
        assert_eq!(
            v(r#"(nth (compile-match "README.md:7:matched text") 1)"#),
            "7"
        );
        assert_eq!(
            v(r#"(nth (compile-match "README.md:7:matched text") 2)"#),
            "1"
        );
        // plain prose → no match
        assert_eq!(
            v(r#"(if (compile-match "Compiling macros v0.1.0") "hit" "miss")"#),
            "\"miss\""
        );
    }

    /// Streaming records each error against its *compilation* line, and the final
    /// re-render faces those lines plus the status footer at the right index.
    #[test]
    fn streaming_and_faced_render() {
        let (engine, _rx) = engine();
        engine.eval(r#"(set! *compile-last* "make")"#).unwrap();
        engine.eval(r#"(set! *compile-dir* "/proj")"#).unwrap();
        engine.eval("(set! *compile-out* '())").unwrap();
        engine.eval("(set! *compile-errors* '())").unwrap();
        engine.eval("(set! *compile-line* 2)").unwrap();
        // Feed three output lines; the middle one is an error at *compilation* line 3.
        engine.eval(r#"(compile-output "Compiling")"#).unwrap();
        engine
            .eval(r#"(compile-output "src/x.c:3:9: error: oops")"#)
            .unwrap();
        engine.eval(r#"(compile-output "more output")"#).unwrap();
        // One error recorded, on comp-line 3 (header is lines 0-1, output starts at 2).
        assert_eq!(
            engine
                .eval("(length *compile-errors*)")
                .unwrap()
                .value
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            engine
                .eval("(car (car *compile-errors*))")
                .unwrap()
                .value
                .as_deref(),
            Some("3")
        );
        // Finishing re-renders with the error line + status line faced.
        match engine
            .eval(r#"(compile-done "2")"#)
            .unwrap()
            .commands
            .as_slice()
        {
            [
                EditorCommand::RenderBuffer {
                    name,
                    text,
                    line_faces,
                    quiet: false,
                    ..
                },
                EditorCommand::Message(m),
            ] => {
                assert_eq!(name, "*compilation*");
                // The header names the cwd (Emacs's "Entering directory").
                assert!(
                    text.starts_with("$ cd /proj && make\n\n"),
                    "header preserved, got:\n{text}"
                );
                assert!(text.contains("Compilation exited abnormally with code 2"));
                // error line (3) is red; status line (last) is also red on failure.
                let last = text.split('\n').count() - 1;
                assert!(
                    line_faces.contains(&(3, "compilation-error".into())),
                    "faces: {line_faces:?}"
                );
                assert!(
                    line_faces.contains(&(last, "compilation-error".into())),
                    "faces: {line_faces:?}"
                );
                assert!(m.contains("1 error"), "summary: {m}");
            }
            other => panic!("expected RenderBuffer + Message, got {other:?}"),
        }
    }

    /// compile-run claims the next-error source, so the unified next-error walks
    /// the compilation errors (jumping to the source in another window).
    #[test]
    fn next_error_routes_to_compile() {
        let (engine, _rx) = engine();
        engine.eval(r#"(set! *compile-dir* "/proj")"#).unwrap();
        engine.eval("(set! *compile-out* '())").unwrap();
        engine.eval("(set! *compile-errors* '())").unwrap();
        engine.eval("(set! *compile-line* 2)").unwrap();
        engine.eval("(set! *compile-idx* -1)").unwrap();
        engine
            .eval(r#"(set! *next-error-source* "compile")"#)
            .unwrap();
        // Two errors; the file must exist for the jump (use this very source file).
        let here = concat!(env!("CARGO_MANIFEST_DIR"), "/src/script/mod.rs");
        engine
            .eval(&format!(r#"(compile-output "{here}:5:1: error: a")"#))
            .unwrap();
        engine
            .eval(&format!(r#"(compile-output "{here}:9:1: error: b")"#))
            .unwrap();
        // First next-error opens the file in another window and (once it is
        // current — open-file is async) jumps to line 5 (4 0-based).
        let pending_line = |engine: &ScriptEngine| {
            engine
                .eval("(list-ref *visit-pending* 2)")
                .unwrap()
                .value
                .unwrap()
        };
        let cmds = engine.eval("(next-error)").unwrap();
        assert!(
            cmds.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RunWithTimer { callback, .. } if callback == "visit-location-step"
            )),
            "expected a deferred visit, got {:?}",
            cmds.commands
        );
        assert_eq!(pending_line(&engine), "4");
        assert!(
            cmds.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::OpenFileOtherWindow(_)))
        );
        // Second advances to the next error (line 9 → 8 0-based).
        engine.eval("(next-error)").unwrap();
        assert_eq!(pending_line(&engine), "8");
    }

    #[test]
    fn projectile_grep_goto_opens_file_and_jumps_line() {
        // projectile.scm depends on the rest of the bundled library, so load it all.
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        // grep-files emits 1-based `path:line:text`; selecting a match must open
        // the file and, once it has loaded (open-file is async), land on the
        // 0-based line 11. The jump is deferred, not queued behind the open —
        // a GotoLine in the same batch would move point in the OLD buffer.
        let cmds = engine
            .eval(r#"(projectile-grep-goto "/proj/src/main.rs:12:    let x = 1;")"#)
            .unwrap();
        assert!(
            cmds.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::OpenFile(p) if p == "/proj/src/main.rs")),
            "expected OpenFile(/proj/src/main.rs), got {:?}",
            cmds.commands
        );
        assert!(
            !cmds
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::GotoLine(_))),
            "goto must wait for the file to load, got {:?}",
            cmds.commands
        );
        let pending = engine.eval("*visit-pending*").unwrap();
        assert_eq!(
            format!("{:?}", pending.value),
            format!(
                "{:?}",
                engine
                    .eval(r#"(list "" "/proj/src/main.rs" 11 0 0)"#)
                    .unwrap()
                    .value
            )
        );
    }
}

mod dap_lib {
    use super::*;

    fn engine_with_libs() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).expect("a startup script failed to load");
        }
        engine
    }

    /// Every Scheme-side state file resolves into the per-engine test sandbox,
    /// never the developer's real ~/.config/macros (regression: the DAP tests
    /// below once left breakpoints in the real dap-breakpoints file).
    #[test]
    fn state_files_resolve_outside_real_config() {
        let engine = engine_with_libs();
        let s = |q: &str| {
            engine
                .eval(q)
                .unwrap()
                .value
                .unwrap()
                .trim_matches('"')
                .to_string()
        };
        let sandbox = crate::runtime::persistence_directory();
        let real = format!(
            "{}/.config/macros",
            std::env::var("HOME").unwrap_or_default()
        );
        for q in [
            "(persistence-dir)",
            "(dap--bp-file)",
            "(saveplace-file)",
            "(recentf-file)",
        ] {
            let path = s(q);
            assert!(
                !path.starts_with(&real),
                "{q} → {path} is the real config dir"
            );
            assert!(
                path.starts_with(std::env::temp_dir().to_str().unwrap()),
                "{q} → {path} not sandboxed"
            );
            // Per-engine: not the test thread's own sandbox.
            assert!(
                !path.starts_with(sandbox.to_str().unwrap()),
                "{q} shares a sandbox"
            );
        }
    }

    /// dap-request stamps sequential `seq`s and dap--on-message routes a
    /// response body back to the stored Scheme callback by `request_seq`.
    #[test]
    fn responses_correlate_to_request_callbacks() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(
                r#"(begin
                     (set! *dap-session* 99)   ; pretend a transport is up
                     (define dap-test-got "")
                     (dap-request "evaluate" (hash "expression" "x")
                                  (lambda (body) (set! dap-test-got (dap--str body 'result)))))"#,
            )
            .unwrap();
        // The response to the wrong seq is ignored; the right one fires.
        let _ = engine.eval(
            r#"(dap--on-message
                 "{\"type\":\"response\",\"request_seq\":42,\"success\":true,\"command\":\"evaluate\",\"body\":{\"result\":\"nope\"}}")"#,
        );
        assert_eq!(v("dap-test-got"), "\"\"");
        let _ = engine.eval(
            r#"(dap--on-message
                 "{\"type\":\"response\",\"request_seq\":1,\"success\":true,\"command\":\"evaluate\",\"body\":{\"result\":\"42\"}}")"#,
        );
        assert_eq!(v("dap-test-got"), "\"42\"");
        assert_eq!(
            v("(length *dap-pending*)"),
            "0",
            "pending entry not consumed"
        );
    }

    /// A `stopped` event flips the state machine, records the thread, and the
    /// stackTrace response populates the frames + selects the innermost.
    #[test]
    fn stopped_event_updates_state_thread_and_frames() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine.eval(r#"(set! *dap-session* 99)"#).unwrap();
        let _ = engine.eval(
            r#"(dap--on-message
                 "{\"type\":\"event\",\"event\":\"stopped\",\"body\":{\"reason\":\"breakpoint\",\"threadId\":7}}")"#,
        );
        assert_eq!(v("(eq? *dap-state* 'stopped)"), "#t");
        assert_eq!(v("*dap-thread*"), "7");
        // Answer the stackTrace request (the most recent seq). The frame's
        // source doesn't exist, so the jump is skipped but the selection isn't.
        let _ = engine.eval(
            r#"(dap--on-message
                 (string-append
                   "{\"type\":\"response\",\"request_seq\":" (int->string *dap-seq*)
                   ",\"success\":true,\"command\":\"stackTrace\",\"body\":{\"stackFrames\":"
                   "[{\"id\":3,\"name\":\"main\",\"line\":10,\"source\":{\"path\":\"/nonexistent/x.py\"}}]}}"))"#,
        );
        assert_eq!(v("(length *dap-frames*)"), "1");
        assert_eq!(v("*dap-frame-idx*"), "0");
        assert_eq!(v("(dap--current-frame-id)"), "3");
    }

    /// Breakpoint bookkeeping: per-file lookup, distinct files, condition
    /// replacement, and the unverified marking from a setBreakpoints response.
    #[test]
    fn breakpoint_bookkeeping_and_verification() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(
                r#"(set! *dap-breakpoints*
                     (list (list "/a.py" 3 "") (list "/a.py" 9 "n > 2") (list "/b.go" 5 "")))"#,
            )
            .unwrap();
        assert_eq!(v(r#"(length (dap--bps-for "/a.py"))"#), "2");
        assert_eq!(v(r#"(length (dap--breakpoint-files))"#), "2");
        assert_eq!(v(r#"(nth (dap--bp-at "/a.py" 9) 2)"#), "\"n > 2\"");
        assert_eq!(v(r#"(dap--bp-at "/a.py" 4)"#), "#f");
        // The adapter verifies the first /a.py breakpoint but not the second.
        engine
            .eval(
                r#"(dap--note-verified "/a.py"
                     (list (hash 'verified #t) (hash 'verified #f)))"#,
            )
            .unwrap();
        assert_eq!(
            v(r#"(if (member (cons "/a.py" 9) *dap-bp-unverified*) #t #f)"#),
            "#t"
        );
        assert_eq!(
            v(r#"(if (member (cons "/a.py" 3) *dap-bp-unverified*) #t #f)"#),
            "#f"
        );
        // Setting a condition on an existing line replaces, not duplicates.
        engine
            .eval(r#"(begin (set! *dap--cond-target* (list "/a.py" 3)) (dap--set-condition "x == 1"))"#)
            .unwrap();
        assert_eq!(v(r#"(length (dap--bps-for "/a.py"))"#), "2");
        assert_eq!(v(r#"(nth (dap--bp-at "/a.py" 3) 2)"#), "\"x == 1\"");
    }

    /// Adapter selection by file extension (debugpy for .py, delve for .go).
    #[test]
    fn adapter_registry_matches_extensions() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        assert_eq!(v(r#"(car (dap--adapter-for "/x/app.py"))"#), "\"debugpy\"");
        assert_eq!(v(r#"(car (dap--adapter-for "/x/main.go"))"#), "\"delve\"");
        assert_eq!(v(r#"(dap--adapter-for "/x/lib.rs")"#), "#f");
    }

    /// The panel build renders threads/stack/scopes/breakpoints from seeded
    /// state and records the RET navigation tables.
    #[test]
    fn panel_build_renders_sections_and_nav_tables() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval(
                r#"(begin
                     (set! *dap-state* 'stopped)
                     (set! *dap-stopped-reason* "breakpoint")
                     (set! *dap-adapter* (dap--adapter-for "/x/app.py"))
                     (set! *dap-thread* 1)
                     (set! *dap-threads* (list (hash 'id 1 'name "MainThread")))
                     (set! *dap-frames* (list (hash 'id 3 'name "fetch" 'line 15
                                                    'source (hash 'path "/x/app.py"))))
                     (set! *dap-frame-idx* 0)
                     (set! *dap-scopes* (list (list "Locals" 12 #f
                                                    (list (hash 'name "resp" 'value "Response"
                                                                'variablesReference 40)))))
                     (set! *dap-breakpoints* (list (list "/x/app.py" 14 "")))
                     (dap-ui--build))"#,
            )
            .unwrap();
        let text = v("(section-text)");
        assert!(text.contains("Debug: debugpy"), "header missing: {text}");
        assert!(
            text.contains("stopped: breakpoint"),
            "state missing: {text}"
        );
        assert!(text.contains("MainThread"), "threads missing: {text}");
        assert!(text.contains("fetch"), "stack missing: {text}");
        assert!(text.contains("resp = Response"), "locals missing: {text}");
        assert!(text.contains("app.py:14"), "breakpoints missing: {text}");
        // The expandable variable landed in the RET table with its varref.
        assert_eq!(v("(length *dap-ui--var-lines*)"), "1");
        assert_eq!(v("(cdr (car *dap-ui--var-lines*))"), "40");
        assert_eq!(v("(length *dap-ui--frame-lines*)"), "1");
    }

    /// delve listens on `:0`; the port comes from its announcement line.
    #[test]
    fn delve_port_parsed_from_announcement() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        assert_eq!(
            v(r#"(dap--delve-port "DAP server listening at: 127.0.0.1:53211")"#),
            "53211"
        );
        assert_eq!(v(r#"(dap--delve-port "Type 'dlv help' for list")"#), "#f");
    }

    /// Output for a console that isn't on screen is held in a capped backlog
    /// instead of `append-to-buffer`, which would switch the selected window.
    #[test]
    fn hidden_console_output_is_backlogged_not_focus_stealing() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        let out = engine.eval(r#"(dap--console-append "hello\n")"#).unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::AppendToBuffer { .. })),
            "appended to a hidden console: {:?}",
            out.commands
        );
        assert_eq!(v("*dap--console-backlog*"), "\"hello\\n\"");
        engine
            .eval(r#"(dap--console-append (make-string 70000 #\a))"#)
            .unwrap();
        assert_eq!(v("(string-length *dap--console-backlog*)"), "65536");
    }

    /// A force-kill timer only reaps the session it was scheduled for, and
    /// dap-quit resets a session stuck "starting" with no transport.
    #[test]
    fn force_kill_is_pinned_and_quit_resets_starting() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        engine
            .eval("(begin (set! *dap-session* 99) (dap--schedule-kill) (set! *dap-session* 100))")
            .unwrap();
        let out = engine.eval("(dap--force-kill)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::DapKill { .. })),
            "killed the wrong session"
        );
        engine.eval("(set! *dap-session* 99)").unwrap();
        let out = engine.eval("(dap--force-kill)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::DapKill { id: 99 })),
            "scheduled session not killed: {:?}",
            out.commands
        );
        engine
            .eval("(begin (set! *dap-session* -1) (set! *dap-state* 'starting) (dap-quit))")
            .unwrap();
        assert_eq!(v("(eq? *dap-state* 'dead)"), "#t");
    }

    /// Jumping to a file that isn't open parks the goto (open-file is async)
    /// for the find-file-hook instead of moving point in the current buffer.
    #[test]
    fn jump_to_unopened_file_is_deferred_to_find_file_hook() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        let out = engine
            .eval(r#"(dap--visit "/nonexistent-dap/x.py" 12 #t)"#)
            .unwrap();
        assert!(
            matches!(out.commands.as_slice(), [EditorCommand::OpenFile(p)] if p == "/nonexistent-dap/x.py"),
            "expected only OpenFile: {:?}",
            out.commands
        );
        assert_eq!(v("(nth *dap--pending-jump* 1)"), "12");
    }

    /// file-truename resolves symlinks (the adapter reports real paths) and
    /// passes a nonexistent path through unchanged.
    #[test]
    fn file_truename_resolves_symlinks() {
        let engine = engine_with_libs();
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        let dir = std::env::temp_dir().join(format!("macros-truename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.py");
        std::fs::write(&real, "").unwrap();
        let link = dir.join("link.py");
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(unix)]
        assert_eq!(
            v(&format!("(file-truename {:?})", link.display().to_string())),
            format!(
                "{:?}",
                std::fs::canonicalize(&real).unwrap().display().to_string()
            )
        );
        assert_eq!(
            v(r#"(file-truename "/nonexistent-dap/y.py")"#),
            "\"/nonexistent-dap/y.py\""
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

mod test_runner_lib {
    use super::*;

    fn engine() -> (ScriptEngine, UnboundedReceiver<ScriptOutcome>) {
        let (engine, rx) = ScriptEngine::new();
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
            .eval(include_str!("../../../scheme/shell.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/test-runner.scm"))
            .expect("test-runner.scm loads");
        (engine, rx)
    }

    fn v(engine: &ScriptEngine, q: &str) -> String {
        engine
            .eval(q)
            .unwrap_or_else(|e| panic!("{q}: {e}"))
            .value
            .unwrap_or_default()
    }

    /// Evaluate `(f text line)` for a source text given as a Rust string.
    fn at(engine: &ScriptEngine, f: &str, text: &str, line: usize) -> String {
        engine.eval(&format!("(define src {text:?})")).unwrap();
        v(engine, &format!("({f} src {line})"))
    }

    #[test]
    fn steel_files_use_the_steel_runner() {
        let (engine, _rx) = engine();
        assert_eq!(
            v(&engine, r#"(test-language-of "lib/util.scm")"#),
            r#""steel""#
        );
        assert_eq!(
            v(
                &engine,
                r#"(test-command 'file "steel" "tests/util.scm" "" 0)"#
            ),
            r#"("steel 'tests/util.scm'" . #f)"#
        );
        // No suite command: the steel CLI runs one file at a time.
        assert_eq!(
            v(&engine, r#"(car (test-command 'project "steel" "" "" 0))"#),
            "#f"
        );
        // `executable-find` answers "" for something that isn't installed.
        assert_eq!(
            v(
                &engine,
                r#"(executable-find "surely-not-a-real-program-xyz")"#
            ),
            r#""""#
        );
    }

    const RUST: &str = r#"use std::fmt;

fn helper() -> u32 { 1 }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_numbers() {
        let s = "{ not a brace }";
        assert_eq!(helper(), 1); // }
    }

    mod nested {
        #[tokio::test]
        #[should_panic]
        async fn deep_one() {
            if true {
                panic!();
            }
        }
    }

    fn not_a_test() {
        let x = 1;
    }
}
"#;

    #[test]
    fn rust_enclosing_test_and_module_path() {
        let (engine, _rx) = engine();
        // Inside adds_numbers (brace in a string/comment doesn't confuse depth).
        assert_eq!(
            at(&engine, "test-rust-point", RUST, 11),
            r#"(("tests") "adds_numbers")"#
        );
        // On the fn line itself, and on its closing brace.
        assert_eq!(
            at(&engine, "test-rust-point", RUST, 9),
            r#"(("tests") "adds_numbers")"#
        );
        assert_eq!(
            at(&engine, "test-rust-point", RUST, 12),
            r#"(("tests") "adds_numbers")"#
        );
        // Nested module, attribute stack with #[should_panic] between.
        assert_eq!(
            at(&engine, "test-rust-point", RUST, 19),
            r#"(("tests" "nested") "deep_one")"#
        );
        // A non-test fn, the space between tests, and non-test code: none.
        assert_eq!(at(&engine, "test-rust-point", RUST, 25), "#f");
        assert_eq!(at(&engine, "test-rust-point", RUST, 13), "#f");
        assert_eq!(at(&engine, "test-rust-point", RUST, 2), "#f");

        // Unicode identifiers in Rust, Python, and Go tests are not truncated.
        let rust_u = "mod café {\n    #[tokio::test]\n    async fn handles_café_input() {\n        assert!(true);\n    }\n}\n";
        assert_eq!(
            at(&engine, "test-rust-point", rust_u, 3),
            r#"(("café") "handles_café_input")"#
        );
        let py_u = "class TestCafé:\n    async def test_café(self):\n        assert True\n";
        assert_eq!(
            at(&engine, "test-python-point", py_u, 2),
            r#""TestCafé::test_café""#
        );
        let go_u = "func TestCafé(t *testing.T) {\n\tt.Log(\"ok\")\n}\n";
        assert_eq!(at(&engine, "test-go-point", go_u, 1), r#""TestCafé""#);
    }

    #[test]
    fn rust_file_targets() {
        let (engine, _rx) = engine();
        for (rel, want) in [
            ("src/script/tests.rs", r#"("" . "script::tests")"#),
            ("src/editor/mod.rs", r#"("" . "editor")"#),
            ("src/main.rs", r#"("" . "")"#),
            ("tests/integration.rs", r#"("--test integration " . "")"#),
            ("src/bin/tool.rs", r#"("--bin tool " . "")"#),
        ] {
            assert_eq!(
                v(&engine, &format!("(test-rust-file-target {rel:?})")),
                want,
                "{rel}"
            );
        }
        engine.eval(&format!("(define src {RUST:?})")).unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(test-command 'point "rust" "src/calc.rs" src 19)"#
            ),
            r#"("cargo test calc::tests::nested::deep_one" . #f)"#
        );
        assert_eq!(
            v(
                &engine,
                r#"(test-command 'file "rust" "tests/it.rs" src 0)"#
            ),
            r#"("cargo test --test it " . #f)"#
        );
        assert_eq!(
            v(
                &engine,
                r#"(test-command 'file "rust" "src/calc.rs" src 0)"#
            ),
            r#"("cargo test calc::" . #f)"#
        );
        assert_eq!(
            v(
                &engine,
                r#"(cdr (test-command 'point "rust" "src/calc.rs" src 2))"#
            ),
            r#""Point is not inside a #[test] function""#
        );
    }

    const PY: &str = "import pytest\n\nclass TestMath:\n    def setup_method(self):\n        pass\n\n    def test_add(self):\n        x = 1\n\n        assert x == 1\n\n@pytest.mark.slow\ndef test_top():\n    def inner():\n        pass\n    inner()\n";

    #[test]
    fn python_pytest_node_ids() {
        let (engine, _rx) = engine();
        assert_eq!(
            at(&engine, "test-python-point", PY, 9),
            r#""TestMath::test_add""#
        );
        // A blank line inside the method still belongs to it.
        assert_eq!(
            at(&engine, "test-python-point", PY, 8),
            r#""TestMath::test_add""#
        );
        // In the class but not in a test → the class.
        assert_eq!(at(&engine, "test-python-point", PY, 4), r#""TestMath""#);
        // A nested helper inside a top-level test → the test.
        assert_eq!(at(&engine, "test-python-point", PY, 14), r#""test_top""#);
        assert_eq!(at(&engine, "test-python-point", PY, 0), "#f");
        engine.eval(&format!("(define src {PY:?})")).unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'point "python" "tests/test_m.py" src 9))"#
            ),
            r#""python -m pytest 'tests/test_m.py::TestMath::test_add'""#
        );
    }

    const GO: &str = "package calc\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(1, 2) != 3 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n\nfunc helper() int { return 1 }\n\nfunc TestSub(t *testing.T) {}\n";

    #[test]
    fn go_test_names() {
        let (engine, _rx) = engine();
        assert_eq!(at(&engine, "test-go-point", GO, 6), r#""TestAdd""#);
        assert_eq!(at(&engine, "test-go-point", GO, 10), "#f");
        assert_eq!(at(&engine, "test-go-point", GO, 2), "#f");
        engine.eval(&format!("(define src {GO:?})")).unwrap();
        assert_eq!(
            v(&engine, "(test-go-file-names src)"),
            r#"("TestAdd" "TestSub")"#
        );
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'point "go" "calc_test.go" src 6))"#
            ),
            r#""go test -run '^TestAdd$' .""#
        );
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'file "go" "calc_test.go" src 6))"#
            ),
            r#""go test -run '^(TestAdd|TestSub)$' .""#
        );
    }

    const JS: &str = "import { sum } from './sum';\n\ndescribe('sum', () => {\n  it(\"adds (1+2)\", () => {\n    expect(sum(1, 2)).toBe(3);\n  });\n\n  test.only(`it's fine`, () => {});\n});\n";

    #[test]
    fn js_test_names_and_runner_detection() {
        let (engine, _rx) = engine();
        assert_eq!(at(&engine, "test-js-point", JS, 4), r#""adds (1+2)""#);
        assert_eq!(at(&engine, "test-js-point", JS, 7), r#""it's fine""#);
        assert_eq!(at(&engine, "test-js-point", JS, 2), r#""sum""#);
        assert_eq!(at(&engine, "test-js-point", JS, 0), "#f");
        assert_eq!(
            v(
                &engine,
                r#"(test-js-runner "{\"devDependencies\": {\"vitest\": \"1\"}}")"#
            ),
            r#""vitest""#
        );
        assert_eq!(
            v(
                &engine,
                r#"(test-js-runner "{\"scripts\": {\"test\": \"jest\"}}")"#
            ),
            r#""jest""#
        );
        assert_eq!(v(&engine, r#"(test-js-runner "{}")"#), r#""npm""#);
        engine.eval(&format!("(define src {JS:?})")).unwrap();
        // The -t pattern is regex-escaped and shell-quoted.
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'point "jest" "src/sum.test.ts" src 4))"#
            ),
            r#""npx jest 'src/sum.test.ts' -t 'adds \\(1\\+2\\)'""#
        );
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'point "vitest" "a.test.ts" src 7))"#
            ),
            r#""npx vitest run 'a.test.ts' -t 'it'\\''s fine'""#
        );
    }

    #[test]
    fn zig_and_custom_templates() {
        let (engine, _rx) = engine();
        let zig = "const std = @import(\"std\");\n\ntest \"adds\" {\n    try std.testing.expect(true);\n}\n";
        assert_eq!(at(&engine, "test-zig-point", zig, 3), r#""adds""#);
        engine
            .eval(r#"(test-runner-set-command "rust" 'point "cargo nextest run {filter}")"#)
            .unwrap();
        engine.eval(&format!("(define src {RUST:?})")).unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'point "rust" "src/lib.rs" src 11))"#
            ),
            r#""cargo nextest run tests::adds_numbers""#
        );
        // The other kinds are untouched.
        assert_eq!(
            v(
                &engine,
                r#"(car (test-command 'project "rust" "src/lib.rs" src 11))"#
            ),
            r#""cargo test""#
        );
    }

    /// End to end: point in a Rust test in a real temp crate → `test-at-point`
    /// launches cargo in the crate root through compile-mode, and
    /// `test-rerun-last` repeats it there.
    #[test]
    fn test_at_point_runs_in_crate_root_and_reruns() {
        let (engine, _rx) = engine();
        let root = fresh_persistence_dir();
        std::fs::write(format!("{root}/Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::create_dir_all(format!("{root}/src")).unwrap();
        let file = format!("{root}/src/calc.rs");
        std::fs::write(&file, RUST).unwrap();
        engine.set_snapshot(EditorSnapshot {
            path: file.clone(),
            directory: format!("{root}/src"),
            text: Rope::from_str(RUST),
            line: 11,
            ..Default::default()
        });
        let ran = |out: &EvalResult| {
            out.commands.iter().any(|c| match c {
                EditorCommand::MakeProcess(p) => {
                    p.args.iter().any(|a| a.contains(&root))
                        && p.args
                            .iter()
                            .any(|a| a.contains("cargo test calc::tests::adds_numbers"))
                }
                _ => false,
            })
        };
        let out = engine.eval("(test-at-point)").unwrap();
        assert!(ran(&out), "{:?}", out.commands);
        // Finish the run so the compile lane is free again, then rerun.
        engine.eval(r#"(compile-done "0")"#).unwrap();
        let out = engine.eval("(test-rerun-last)").unwrap();
        assert!(ran(&out), "{:?}", out.commands);
        // recompile (`g` in *compilation*) stays pinned to the crate root.
        assert_eq!(v(&engine, "*compile-fixed-dir*"), format!("{root:?}"));
    }
}
