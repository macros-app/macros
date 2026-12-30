//! End-to-end major, minor, derived, and globalized mode tests.

use gpui::{Entity, TestAppContext};

use super::test_harness::{
    KeyStyle, headless_editor, headless_run_script as run_cmd, headless_settle,
};
use super::*;

fn setup(cx: &mut TestAppContext, text: &str) -> Entity<Editor> {
    headless_editor(cx, KeyStyle::Evil, text)
}

fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    headless_settle(editor, cx, 12);
}

#[gpui::test]
fn rust_mode_hook_alias_fires(cx: &mut gpui::TestAppContext) {
    // run_mode_hooks_once fires <mode>, <mode>-hook AND <mode>-mode-hook, so
    // the Emacs-style `(add-hook "rust-mode-hook" …)` works for the bare-named
    // bundled modes (rust-mode → mode "rust").
    let editor = setup(cx, "fn main() {}");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define *seen* #f)
               (add-hook "rust-mode-hook" (lambda () (set! *seen* #t)))
               (rust-mode)"#,
            cx,
        );
    });
    settle(&editor, cx);
    let seen = editor.read_with(cx, |e, _| {
        e.script
            .eval("(if *seen* \"y\" \"n\")")
            .unwrap()
            .value
            .unwrap()
    });
    assert_eq!(seen, "\"y\"");
}

#[gpui::test]
fn derived_mode_chain_hooks_and_grammar(cx: &mut gpui::TestAppContext) {
    // A registered ga → gb → gc chain: hooks fire bottom-up (furthest
    // ancestor first), each mode exactly once — fundamental included once,
    // no macro-side double fire — and the grammar comes from the nearest
    // ancestor that declares one (gb's :language rust).
    let editor = setup(cx, "text");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define *mode-trace* '())
               (define (trace! tag) (set! *mode-trace* (cons tag *mode-trace*)))
               (add-hook "fundamental-hook" (lambda () (trace! "fundamental")))
               (define-derived-mode ga-mode fundamental "A.")
               (define-derived-mode gb-mode ga-mode "B." :language rust)
               (define-derived-mode gc-mode gb-mode "C.")
               (add-hook "ga-mode-hook" (lambda () (trace! "ga")))
               (add-hook "gb-mode-hook" (lambda () (trace! "gb")))
               (add-hook "gc-mode-hook" (lambda () (trace! "gc")))
               (gc-mode)"#,
            cx,
        );
    });
    settle(&editor, cx);
    let trace = editor.read_with(cx, |e, _| {
        e.script
            .eval("(reverse *mode-trace*)")
            .unwrap()
            .value
            .unwrap()
    });
    assert_eq!(trace, "(\"fundamental\" \"ga\" \"gb\" \"gc\")");
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.active.modes.names(),
            vec!["fundamental", "ga", "gb", "gc"]
        );
        assert_eq!(e.active_language().as_deref(), Some("rust"));
    });
}

#[gpui::test]
fn minor_modes_stack_precedence_and_survival(cx: &mut gpui::TestAppContext) {
    // Minor modes are real stack entries above the major: keys resolve from
    // the mode's own maps (two modes can share a chord), the lighter renders
    // in the mode line, and they SURVIVE a major-mode switch (Emacs parity).
    let editor = setup(cx, "text");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define-minor-mode ma-mode "A." :lighter " MA" :keymap (("ctrl-c a" ma-cmd)))
               (define-minor-mode mb-mode "B." :lighter " MB" :keymap (("ctrl-c a" mb-cmd)))
               (ma-mode 1)
               (mb-mode 1)
               (set-major-mode "fundamental")"#,
            cx,
        );
    });
    settle(&editor, cx);
    editor.read_with(cx, |e, _| {
        // Both minors on, stacked above the major — and still on after the
        // major-mode switch to fundamental.
        assert_eq!(
            e.active.modes.names(),
            vec!["fundamental", "ma-mode", "mb-mode"]
        );
        // The mode line renders lighters for minors, names for majors.
        let text: String = e
            .mode_line_segments()
            .iter()
            .map(|(t, _)| t.as_str())
            .collect();
        assert!(
            text.contains("fundamental") && text.contains("MA") && text.contains("MB"),
            "mode line: {text}"
        );
        // major-mode reporting ignores minors.
        assert_eq!(e.active.modes.major(), "fundamental");
    });
}

/// `(describe-mode-text)` — the `C-h m` report — for the active buffer.
fn describe_mode(editor: &Entity<Editor>, cx: &mut TestAppContext) -> String {
    editor.update(cx, |e, _| {
        e.publish_point();
        e.script
            .eval("(describe-mode-text)")
            .unwrap()
            .value
            .unwrap()
    })
}

#[gpui::test]
fn abbrev_and_spell_modes_live_on_each_buffers_stack(cx: &mut gpui::TestAppContext) {
    // abbrev-mode and spell-mode have no Scheme-side state: the buffer's mode
    // stack is the only truth. They are per-buffer, survive a major-mode
    // switch, and C-h m lists them from the stack.
    let editor = setup(cx, "helllo wrld");
    editor.update(cx, |e, _| {
        e.inactive
            .push(make_document("other.txt".into(), None, "other"));
    });
    // A backend symbol with no checker arm: spell-mode turns on without
    // touching the OS (nothing to check against in CI).
    run_cmd(&editor, cx, "(set! *spell-backend* 'test)");
    run_cmd(&editor, cx, "(abbrev-mode)");
    run_cmd(&editor, cx, "(spell-mode)");
    editor.read_with(cx, |e, _| {
        assert!(
            e.active.modes.minor("abbrev-mode"),
            "{:?}",
            e.active.modes.names()
        );
        assert!(
            e.active.modes.minor("spell-mode"),
            "{:?}",
            e.active.modes.names()
        );
    });
    let report = describe_mode(&editor, cx);
    assert!(
        report.contains("abbrev-mode") && report.contains("spell-mode"),
        "C-h m: {report}"
    );

    // Per-buffer: another buffer has neither, and C-h m there lists neither.
    run_cmd(&editor, cx, r#"(switch-to-buffer "other.txt")"#);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "other.txt");
        assert!(!e.active.modes.minor("abbrev-mode"));
        assert!(!e.active.modes.minor("spell-mode"));
    });
    let report = describe_mode(&editor, cx);
    assert!(
        !report.contains("abbrev-mode") && !report.contains("spell-mode"),
        "C-h m: {report}"
    );
    // Toggling here leaves test.txt alone (and vice versa below).
    run_cmd(&editor, cx, "(abbrev-mode)");
    run_cmd(&editor, cx, "(abbrev-mode)");

    // Back in test.txt both are still on — no switch-hook re-sync needed —
    // and they survive a major-mode switch.
    run_cmd(&editor, cx, r#"(switch-to-buffer "test.txt")"#);
    run_cmd(&editor, cx, r#"(set-major-mode "fundamental")"#);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "test.txt");
        assert_eq!(e.active.modes.major(), "fundamental");
        assert!(
            e.active.modes.minor("abbrev-mode"),
            "{:?}",
            e.active.modes.names()
        );
        assert!(
            e.active.modes.minor("spell-mode"),
            "{:?}",
            e.active.modes.names()
        );
        let text: String = e
            .mode_line_segments()
            .iter()
            .map(|(t, _)| t.as_str())
            .collect();
        assert!(
            text.contains("abbrev") && text.contains("spell"),
            "mode line: {text}"
        );
    });

    // Disabling pops the entries (spell's cleanup runs with it).
    run_cmd(&editor, cx, "(spell-mode)");
    run_cmd(&editor, cx, "(abbrev-mode)");
    editor.read_with(cx, |e, _| {
        assert!(!e.active.modes.minor("abbrev-mode"));
        assert!(!e.active.modes.minor("spell-mode"));
    });
    let errors = editor.read_with(cx, |e, _| {
        e.script
            .eval("(length *spell-errors*)")
            .unwrap()
            .value
            .unwrap()
    });
    assert_eq!(errors, "0");
}

#[gpui::test]
fn abbrev_mode_default_turns_on_new_buffers_but_an_off_buffer_stays_off(
    cx: &mut gpui::TestAppContext,
) {
    let editor = setup(cx, "text");
    run_cmd(&editor, cx, "(set-abbrev-mode-default #t)");
    editor.update(cx, |e, _| {
        e.inactive.push(make_document("a.txt".into(), None, "a"));
        e.inactive.push(make_document("b.txt".into(), None, "b"));
    });
    // First activation pushes the :init-value mode.
    run_cmd(&editor, cx, r#"(switch-to-buffer "a.txt")"#);
    editor.read_with(cx, |e, _| {
        assert!(
            e.active.modes.minor("abbrev-mode"),
            "{:?}",
            e.active.modes.names()
        );
    });
    // a.txt turns itself off; that sticks across switches.
    run_cmd(&editor, cx, "(abbrev-mode)");
    run_cmd(&editor, cx, r#"(switch-to-buffer "b.txt")"#);
    editor.read_with(cx, |e, _| {
        assert!(
            e.active.modes.minor("abbrev-mode"),
            "b.txt gets the default"
        );
    });
    run_cmd(&editor, cx, r#"(switch-to-buffer "a.txt")"#);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "a.txt");
        assert!(
            !e.active.modes.minor("abbrev-mode"),
            "a.txt's disable must stick"
        );
    });
}

#[gpui::test]
fn auto_mode_beats_extension_detection(cx: &mut gpui::TestAppContext) {
    // A file whose extension has NO built-in language but whose PATH matches
    // a user add-auto-mode entry opens straight into that mode — the Rust
    // table is consulted before extension→language detection, so hooks fire
    // exactly once (no detect-then-override double switch).
    let dir = std::env::temp_dir().join("macros-auto-mode-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.foo");
    std::fs::write(&path, "hello").unwrap();

    let editor = setup(cx, "");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define-derived-mode foo-mode fundamental "F.")
               (add-auto-mode "\\.foo$" "foo-mode")"#,
            cx,
        );
    });
    settle(&editor, cx);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(&editor, cx);
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.active.modes.names(),
            vec!["fundamental", "foo"],
            "auto-mode entry must win"
        );
    });
}

#[gpui::test]
fn auto_mode_runs_derived_mode_body(cx: &mut gpui::TestAppContext) {
    // The Rust auto-mode table dispatches to the mode COMMAND, not a raw
    // SetMajorMode — so a `define-derived-mode` BODY runs when a matching
    // file is opened (the raw-command path skipped it entirely).
    let dir = std::env::temp_dir().join("macros-auto-mode-body-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("b.foo");
    std::fs::write(&path, "hello").unwrap();

    let editor = setup(cx, "");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define *body-ran* #f)
               (define-derived-mode foo-mode fundamental "F."
                 (set! *body-ran* #t))
               (add-auto-mode "\\.foo$" "foo-mode")"#,
            cx,
        );
    });
    settle(&editor, cx);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(&editor, cx);
    let ran = editor.read_with(cx, |e, _| {
        e.script
            .eval("(if *body-ran* \"y\" \"n\")")
            .unwrap()
            .value
            .unwrap()
    });
    assert_eq!(ran, "\"y\"", "derived-mode body must run on auto-mode open");
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.modes.names(), vec!["fundamental", "foo"]);
    });
}

#[gpui::test]
fn auto_mode_body_sees_the_opened_buffer(cx: &mut gpui::TestAppContext) {
    // The auto-mode command runs synchronously inside open_file, so the
    // snapshot must be published first — otherwise the body reads the
    // buffer that was active BEFORE the file opened.
    let dir = std::env::temp_dir().join("macros-auto-mode-snapshot-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("c.foo");
    std::fs::write(&path, "hello").unwrap();

    let editor = setup(cx, "");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define *body-file* #f)
               (define-derived-mode foo-mode fundamental "F."
                 (set! *body-file* (buffer-file-name)))
               (add-auto-mode "\\.foo$" "foo-mode")"#,
            cx,
        );
    });
    settle(&editor, cx);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(&editor, cx);
    let seen = editor.read_with(cx, |e, _| {
        e.script
            .eval("(if (string? *body-file*) *body-file* \"none\")")
            .unwrap()
            .value
            .unwrap()
    });
    assert!(
        seen.contains("c.foo"),
        "body must see the opened file's buffer, got {seen}"
    );
}

#[gpui::test]
fn auto_mode_bundled_mode_keeps_grammar(cx: &mut gpui::TestAppContext) {
    // A bundled mode named through add-auto-mode (`rust-mode`) runs the
    // COMMAND, so the buffer lands in the registered `rust` stack entry with
    // its grammar — not a bare `rust-mode` entry with no language.
    let dir = std::env::temp_dir().join("macros-auto-mode-rust-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("c.foo");
    std::fs::write(&path, "fn main() {}").unwrap();

    let editor = setup(cx, "");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(r#"(add-auto-mode "\\.foo$" "rust-mode")"#, cx);
    });
    settle(&editor, cx);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(&editor, cx);
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.active.modes.major(),
            "rust",
            "bundled mode command must resolve to the registered stack entry"
        );
        assert_eq!(
            e.active_language().as_deref(),
            Some("rust"),
            "bundled mode must keep its grammar when opened via add-auto-mode"
        );
    });
}

#[gpui::test]
fn auto_mode_startup_starts_configured_lsp(cx: &mut gpui::TestAppContext) {
    // Opening a file through add-auto-mode runs the mode command, whose hooks
    // (`fundamental`'s `enable-lsp`) start the server configured for the
    // buffer's language. `sleep` stands in for a real server: it spawns
    // successfully and stays alive (so the client is inserted and not exited)
    // without speaking the protocol — readiness is a real server's concern,
    // covered elsewhere; this pins the WIRING, auto-mode → command → hooks →
    // maybe_start_lsp.
    let dir = std::env::temp_dir().join(format!("macros-auto-mode-lsp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("d.foo");
    std::fs::write(&path, "hello").unwrap();

    let editor = setup(cx, "");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define-derived-mode foo-mode fundamental "F." :language foo)
               (set-lsp "foo" "sleep 1000")
               (add-auto-mode "\\.foo$" "foo-mode")"#,
            cx,
        );
    });
    settle(&editor, cx);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(&editor, cx);
    // The spawn is synchronous within open_file's command apply, but pump a
    // little for the async machinery to settle before asserting.
    let started = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| e.servers.get("foo").is_some_and(|s| !s.exited))
    };
    for _ in 0..40 {
        if started(&editor, cx) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        settle(&editor, cx);
    }
    assert!(started(&editor, cx), "LSP server for `foo` never started");
    editor.read_with(cx, |e, _| {
        assert!(
            e.lsp_log.is_empty(),
            "a successful start must not log errors: {:?}",
            e.lsp_log.iter().collect::<Vec<_>>()
        );
    });
}

#[gpui::test]
fn auto_mode_lsp_spawn_failure_is_reported(cx: &mut gpui::TestAppContext) {
    // A server configured with a nonexistent binary (bad user config, or the
    // program is genuinely missing) must fail VISIBLY on the auto-mode path:
    // the cause lands in *lsp-log* (persistent) and the echo area, and no
    // half-dead server entry is left in the map.
    let dir = std::env::temp_dir().join(format!("macros-auto-mode-lspfail-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("e.foo");
    std::fs::write(&path, "hello").unwrap();

    let editor = setup(cx, "");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define-derived-mode foo-mode fundamental "F." :language foo)
               (set-lsp "foo" "macros-no-such-lsp-binary-xyz")
               (add-auto-mode "\\.foo$" "foo-mode")"#,
            cx,
        );
    });
    settle(&editor, cx);
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(&editor, cx);
    editor.read_with(cx, |e, _| {
        assert!(
            !e.servers.contains_key("foo"),
            "a failed spawn must not leave a server entry"
        );
        assert!(
            e.lsp_log
                .iter()
                .any(|l| l.contains("could not start")
                    && l.contains("macros-no-such-lsp-binary-xyz")),
            "spawn failure must be recorded in *lsp-log*: {:?}",
            e.lsp_log.iter().collect::<Vec<_>>()
        );
    });
}

#[gpui::test]
fn bundled_language_mode_hook_alias(cx: &mut gpui::TestAppContext) {
    // The registry pass in language-modes.scm gives every bundled language
    // the `<lang>-mode-hook` alias (rust has its own direct test; this pins
    // the loop covering all languages).
    let editor = setup(cx, "fn main() {}");
    editor.update(cx, |e, cx| {
        e.run_script_blocking(
            r#"(define *seen* #f)
               (add-hook "go-mode-hook" (lambda () (set! *seen* #t)))
               (go-mode)"#,
            cx,
        );
    });
    settle(&editor, cx);
    let seen = editor.read_with(cx, |e, _| {
        e.script
            .eval("(if *seen* \"y\" \"n\")")
            .unwrap()
            .value
            .unwrap()
    });
    assert_eq!(seen, "\"y\"");
}

#[gpui::test]
fn minor_mode_toggles_in_one_script_see_each_other(cx: &mut gpui::TestAppContext) {
    // Two toggles in ONE script flip twice (body on each flip) and leave the
    // mode off; a later read in the same script sees a queued enable; the
    // next command reads the applied stack.
    let editor = setup(cx, "text");
    for src in [
        r#"(define *flips* 0)
           (define-minor-mode dbl-mode "D." :lighter " Dbl" (set! *flips* (+ *flips* 1)))"#,
        "(dbl-mode) (dbl-mode)",
    ] {
        editor.update(cx, |e, cx| {
            e.publish_point();
            e.run_script_blocking(src, cx);
        });
        settle(&editor, cx);
    }
    editor.read_with(cx, |e, _| {
        assert!(
            !e.active.modes.minor("dbl-mode"),
            "{:?}",
            e.active.modes.names()
        );
        assert_eq!(e.script.eval("*flips*").unwrap().value.unwrap(), "2");
    });
    editor.update(cx, |e, cx| {
        e.publish_point();
        e.run_script_blocking(
            "(dbl-mode 1) (define *seen* (minor-mode-enabled? 'dbl-mode))",
            cx,
        );
    });
    settle(&editor, cx);
    editor.update(cx, |e, _| {
        assert!(
            e.active.modes.minor("dbl-mode"),
            "{:?}",
            e.active.modes.names()
        );
        assert_eq!(e.script.eval("*seen*").unwrap().value.unwrap(), "#t");
        e.publish_point();
        let fresh = e.script.eval("(minor-mode-enabled? 'dbl-mode)").unwrap();
        assert_eq!(fresh.value.unwrap(), "#t");
        assert_eq!(e.script.eval("*flips*").unwrap().value.unwrap(), "3");
    });
}

#[gpui::test]
fn minor_mode_enable_disable_is_idempotent_at_the_apply(cx: &mut gpui::TestAppContext) {
    // The editor's apply arm is the idempotency point: a redundant enable or
    // disable must not re-push/re-remove, and — the real bug this guards —
    // must not double-fire the mode's hooks (spell's cleanup, a user's
    // counters, would run twice).
    let editor = setup(cx, "text");
    // Each toggle is its own script run — the pre-command snapshot refreshes
    // between evals, exactly as separate keystrokes dispatch in real use.
    for src in [
        r#"(define-minor-mode idem-mode "I." :lighter " Id")"#,
        r#"(define *fires* 0)
           (add-hook "idem-mode-hook" (lambda () (set! *fires* (+ *fires* 1))))"#,
        "(idem-mode 1)",
        "(idem-mode 1)",
        "(idem-mode 1)",
        "(idem-mode 0)",
        "(idem-mode 0)",
    ] {
        editor.update(cx, |e, cx| {
            // Real dispatch publishes the snapshot before every eval
            // (`run_script`/key dispatch); `run_script_blocking` alone
            // doesn't, so publish here to give the toggle's pre-command
            // read the previous command's applied state.
            e.publish_point();
            e.run_script_blocking(src, cx);
        });
        settle(&editor, cx);
    }
    editor.read_with(cx, |e, _| {
        // One stack entry despite three enables; gone despite two disables.
        assert!(
            !e.active.modes.minor("idem-mode"),
            "{:?}",
            e.active.modes.names()
        );
        // Enable + disable = exactly 2 hook fires, not 5.
        let fires = e.script.eval("*fires*").unwrap().value.unwrap();
        assert_eq!(fires, "2", "hook must fire once per real transition");
    });
}

/// Open a fresh temp file `name` as the active buffer (a buffer that did not
/// exist when the test's modes were enabled).
fn open_temp_file(editor: &Entity<Editor>, cx: &mut TestAppContext, tag: &str, name: &str) {
    let dir = std::env::temp_dir().join(format!("macros-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, "hello").unwrap();
    editor.update(cx, |e, cx| {
        e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
    });
    settle(editor, cx);
}

/// Run each script as its own command (fresh pre-command snapshot), the way
/// separate keystrokes dispatch.
fn run_each(editor: &Entity<Editor>, cx: &mut TestAppContext, scripts: &[&str]) {
    for src in scripts {
        editor.update(cx, |e, cx| {
            e.publish_point();
            e.run_script_blocking(src, cx);
        });
        settle(editor, cx);
    }
}

#[gpui::test]
fn global_minor_mode_applies_in_every_buffer(cx: &mut gpui::TestAppContext) {
    // A `:global` mode is one editor-wide state: its key resolves in a buffer
    // opened AFTER enabling, its lighter renders there, its hook fires once
    // per toggle, and disabling removes it everywhere.
    let editor = setup(cx, "text");
    run_each(
        &editor,
        cx,
        &[
            r#"(define-minor-mode gl-mode "G." :global #t :lighter " GL"
                 :keymap (("ctrl-c q" gl-cmd)))
               (define *fires* 0)
               (add-hook "gl-mode-hook" (lambda () (set! *fires* (+ *fires* 1))))"#,
            "(gl-mode 1)",
        ],
    );
    open_temp_file(&editor, cx, "global-minor", "a.txt");
    editor.read_with(cx, |e, _| {
        assert!(e.active.path.is_some(), "the new file is active");
        // Not a stack entry — the global layer.
        assert!(!e.active.modes.minor("gl-mode"));
        assert_eq!(
            e.keymap.resolve(&e.active.modes, "ctrl-c q"),
            Some("(gl-cmd)")
        );
        let text: String = e
            .mode_line_segments()
            .iter()
            .map(|(t, _)| t.as_str())
            .collect();
        assert!(text.contains("GL"), "mode line: {text}");
    });
    // minor-mode-active? sees it in the new buffer, so the toggle flips off.
    run_each(&editor, cx, &["(gl-mode)"]);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.keymap.resolve(&e.active.modes, "ctrl-c q"), None);
        assert!(
            e.inactive
                .iter()
                .all(|d| e.keymap.resolve(&d.modes, "ctrl-c q").is_none())
        );
        let fires = e.script.eval("*fires*").unwrap().value.unwrap();
        assert_eq!(fires, "2", "hook fires once per toggle, not per buffer");
    });
}

#[gpui::test]
fn buffer_local_minor_shadows_global_minor(cx: &mut gpui::TestAppContext) {
    // Precedence: buffer-local minors > global minors > the major chain —
    // regardless of which was enabled first.
    let editor = setup(cx, "text");
    run_each(
        &editor,
        cx,
        &[
            r#"(define-minor-mode loc-mode "L." :keymap (("ctrl-c w" loc-cmd)))
               (define-minor-mode glb-mode "G." :global #t
                 :keymap (("ctrl-c w" glb-cmd) ("ctrl-c e" glb-e)))"#,
            "(loc-mode 1)",
            "(glb-mode 1)",
        ],
    );
    editor.read_with(cx, |e, _| {
        assert_eq!(
            e.keymap.resolve(&e.active.modes, "ctrl-c w"),
            Some("(loc-cmd)")
        );
        assert_eq!(
            e.keymap.resolve(&e.active.modes, "ctrl-c e"),
            Some("(glb-e)")
        );
    });
}

#[gpui::test]
fn globalized_minor_mode_turns_on_in_new_buffers(cx: &mut gpui::TestAppContext) {
    // define-globalized-minor-mode: TURN-ON runs in the current buffer at
    // enable and in each new buffer; switching off clears MODE everywhere.
    let editor = setup(cx, "text");
    run_each(
        &editor,
        cx,
        &[
            r#"(define-minor-mode bl-mode "B." :lighter " BL"
                 :keymap (("ctrl-c b" bl-cmd)))
               (define (turn-on-bl) (bl-mode 1))
               (define-globalized-minor-mode global-bl-mode bl-mode turn-on-bl)"#,
            "(global-bl-mode 1)",
        ],
    );
    editor.read_with(cx, |e, _| {
        assert!(e.keymap.global_minor("global-bl-mode"));
        assert!(
            e.active.modes.minor("bl-mode"),
            "TURN-ON ran in the current buffer: {:?}",
            e.active.modes.names()
        );
    });
    open_temp_file(&editor, cx, "globalized-minor", "b.txt");
    editor.read_with(cx, |e, _| {
        assert!(e.active.path.is_some(), "the new file is active");
        assert!(
            e.active.modes.minor("bl-mode"),
            "TURN-ON ran in the new buffer: {:?}",
            e.active.modes.names()
        );
        assert!(e.inactive.iter().any(|d| d.modes.minor("bl-mode")));
    });
    // Switching the global mode off clears MODE in every buffer.
    run_each(&editor, cx, &["(global-bl-mode 0)"]);
    editor.read_with(cx, |e, _| {
        assert!(!e.keymap.global_minor("global-bl-mode"));
        assert!(!e.active.modes.minor("bl-mode"));
        assert!(
            e.inactive.iter().all(|d| !d.modes.minor("bl-mode")),
            "MODE must be off in every buffer"
        );
    });
}

fn scheme_value(editor: &Entity<Editor>, cx: &mut TestAppContext, src: &str) -> String {
    editor.update(cx, |e, _| {
        e.publish_point();
        e.script.eval(src).unwrap().value.unwrap_or_default()
    })
}

#[gpui::test]
fn minor_mode_body_and_hook_see_the_new_state(cx: &mut TestAppContext) {
    // Emacs's `(if my-mode (setup) (teardown))` idiom: the body and the hook
    // both run AFTER the mode variable flips, so each sees the new state.
    let editor = setup(cx, "text");
    run_cmd(
        &editor,
        cx,
        r#"(define *seen* '())
           (define (note! x) (set! *seen* (append *seen* (list x))))
           (define-minor-mode see-mode "S."
             (note! (if (minor-mode-enabled? 'see-mode) "body-on" "body-off")))
           (define (see-hook)
             (note! (if (minor-mode-enabled? 'see-mode) "hook-on" "hook-off")))
           (add-hook "see-mode-hook" 'see-hook)"#,
    );
    run_cmd(&editor, cx, "(see-mode)");
    run_cmd(&editor, cx, "(see-mode)");
    assert_eq!(
        scheme_value(&editor, cx, "*seen*"),
        r#"("body-on" "hook-on" "body-off" "hook-off")"#
    );
}

#[gpui::test]
fn major_mode_hook_sees_the_new_major_mode(cx: &mut TestAppContext) {
    // Mode hooks are dispatched after SetMajorMode applies; they must read
    // the switched buffer, not the snapshot from before the command.
    let editor = setup(cx, "text");
    run_cmd(
        &editor,
        cx,
        r#"(define *hook-saw* #f)
           (define-derived-mode hk1-mode fundamental "H1.")
           (define-derived-mode hk2-mode fundamental "H2.")
           (define (hk2-hook) (set! *hook-saw* (major-mode)))
           (add-hook "hk2-mode-hook" 'hk2-hook)"#,
    );
    run_cmd(&editor, cx, "(hk1-mode)");
    run_cmd(&editor, cx, "(hk2-mode)");
    assert_eq!(scheme_value(&editor, cx, "*hook-saw*"), r#""hk2""#);
}

#[gpui::test]
fn mode_local_accepts_the_command_name_of_a_derived_mode(cx: &mut TestAppContext) {
    // The docs (and Emacs) name modes by their command — "ml1-mode" or the
    // bare symbol ml1-mode — while the stack and registry use "ml1".
    let editor = setup(cx, "text");
    run_cmd(
        &editor,
        cx,
        r#"(setq-mode-local "ml1-mode" (width 2) (label "one"))
           (define-derived-mode ml1-mode fundamental "M1.")
           (define-derived-mode ml2-mode ml1-mode "M2.")
           (define-derived-mode ml3-mode ml2-mode "M3.")
           (setq-mode-local ml3-mode (label "three"))"#,
    );
    run_cmd(&editor, cx, "(ml3-mode)");
    assert_eq!(
        scheme_value(
            &editor,
            cx,
            r#"(list (mode-local-value 'width 'none)
                     (mode-local-value 'label 'none)
                     (mode-local-value "ml3-mode" 'width 'none)
                     (mode-local-value "ml2-mode" 'label 'none)
                     (mode-local-value 'ml2-mode 'width 'none)
                     (mode-local-value "ml2" 'width 'none))"#
        ),
        r#"(2 "three" 2 "one" 2 2)"#
    );
}

#[gpui::test]
fn help_finds_mode_scoped_bindings(cx: &mut TestAppContext) {
    // C-h k and C-h m must see the keys modes bind: the major chain
    // (inherited keys included), buffer-local minors and global minors.
    let editor = setup(cx, "text");
    run_cmd(
        &editor,
        cx,
        r#"(define (hb-a) #t) (define (hb-c) #t) (define (hb-m) #t) (define (hb-g) #t)
           (define-derived-mode hba-mode fundamental "A." :keymap (("ctrl-c 1" hb-a)))
           (define-derived-mode hbc-mode hba-mode "C." :keymap (("ctrl-c 3" hb-c)))
           (define-minor-mode hbm-mode "M." :keymap (("ctrl-c 9" hb-m)))
           (define-minor-mode hbg-mode "G." :global #t :keymap (("ctrl-c 8" hb-g)))"#,
    );
    run_cmd(&editor, cx, "(hbc-mode) (hbm-mode 1) (hbg-mode 1)");
    for (chord, cmd) in [
        ("ctrl-c 1", "hb-a"),
        ("ctrl-c 3", "hb-c"),
        ("ctrl-c 9", "hb-m"),
        ("ctrl-c 8", "hb-g"),
    ] {
        run_cmd(&editor, cx, &format!(r#"(describe-key-finish "{chord}")"#));
        // The answer lands in the *Help* buffer now (and rendering switches to
        // it), so switch back to the mode-stacked buffer before the next chord.
        let help = editor.read_with(cx, |e, _| e.active.buffer.full_text());
        assert!(
            help.contains(&format!("{chord} runs {cmd}")),
            "{chord}: {help}"
        );
        run_cmd(&editor, cx, r#"(switch-to-buffer "test.txt")"#);
    }
    let text = scheme_value(&editor, cx, "(describe-mode-text)");
    for row in ["ctrl-c 1", "ctrl-c 3", "ctrl-c 9", "ctrl-c 8"] {
        assert!(text.contains(row), "describe-mode lacks {row}:\n{text}");
    }
}

#[gpui::test]
fn init_value_minor_is_retroactive_to_existing_buffers(cx: &mut TestAppContext) {
    // `:init-value` is a defvar-local GLOBAL DEFAULT in Emacs — RETROACTIVE to
    // buffers that already exist when the defining file loads. The old single
    // per-buffer `init_minors_ran` bool meant a mode registered after the
    // buffer's first activation never reached it; per-mode marks fix that.
    let editor = setup(cx, "hello");
    editor.update(cx, |e, cx| {
        // The buffer's first activation has already applied init minors.
        e.push_init_minors();
        // Register an :init-value minor LATE (simulates config load after the
        // buffer's first activation).
        let (cmds, err) = e
            .script
            .eval_collecting(r#"(define-minor-mode late-mode "L." :init-value #t)"#);
        assert!(err.is_none(), "{err:?}");
        for c in cmds {
            e.apply_command(c, cx);
        }
        // The buffer's first activation already ran, so push again — the
        // per-mode mark must treat late-mode as never-applied.
        e.push_init_minors();
        assert!(e.active.modes.minor("late-mode"), "retroactive push failed");
        // A later explicit disable must stick (the mark is set on first
        // application either way).
        e.apply_command(EditorCommand::DisableMinorMode("late-mode".into()), cx);
        e.push_init_minors();
        assert!(!e.active.modes.minor("late-mode"), "disable did not stick");
    });
}

#[gpui::test]
fn explicit_disable_before_first_activation_sticks(cx: &mut TestAppContext) {
    // The init marks used to be set ONLY by push_init_minors, so an explicit
    // toggle in a buffer that had never applied the mode's init didn't count:
    // the next activation re-pushed the mode over the user's disable (repro:
    // define an :init-value mode while *scratch* is active, enable then
    // disable it, switch buffers and back — the mode was on again).
    let editor = setup(cx, "hello");
    editor.update(cx, |e, cx| {
        // Register an :init-value minor BEFORE this buffer's first init push.
        let (cmds, err) = e
            .script
            .eval_collecting(r#"(define-minor-mode pr96-probe-mode "Probe." :init-value #t)"#);
        assert!(err.is_none(), "{err:?}");
        for c in cmds {
            e.apply_command(c, cx);
        }
        assert!(
            !e.active.modes.minor("pr96-probe-mode"),
            "define-minor-mode pushed before any activation"
        );
        // Explicit enable then disable BEFORE the first activation.
        e.apply_command(EditorCommand::EnableMinorMode("pr96-probe-mode".into()), cx);
        assert!(e.active.modes.minor("pr96-probe-mode"), "enable failed");
        e.apply_command(
            EditorCommand::DisableMinorMode("pr96-probe-mode".into()),
            cx,
        );
        assert!(!e.active.modes.minor("pr96-probe-mode"), "disable failed");
        // A no-op disable (mode never on in this buffer) must also count as
        // "off, keep it off".
        let (cmds, err) = e
            .script
            .eval_collecting(r#"(define-minor-mode pr96-idle-mode "Idle." :init-value #t)"#);
        assert!(err.is_none(), "{err:?}");
        for c in cmds {
            e.apply_command(c, cx);
        }
        e.apply_command(EditorCommand::DisableMinorMode("pr96-idle-mode".into()), cx);
        // First activation (and any late-registration re-push): both stay off.
        e.push_init_minors();
        assert!(
            !e.active.modes.minor("pr96-probe-mode"),
            "explicit disable resurrected at first activation"
        );
        assert!(
            !e.active.modes.minor("pr96-idle-mode"),
            "no-op disable resurrected at first activation"
        );
    });
    // Now the repro's exact shape: switch away and back through the REAL
    // activation path (after_activation -> push_init_minors). A fresh buffer
    // that never saw the explicit toggle still gets the init default; this
    // buffer's disable must survive the round trip.
    editor.update(cx, |e, _| {
        e.inactive.push(make_document("b.txt".into(), None, "b"));
    });
    run_cmd(&editor, cx, r#"(switch-to-buffer "b.txt")"#);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "b.txt");
        assert!(
            e.active.modes.minor("pr96-probe-mode"),
            "unmarked buffer must still get the :init-value default"
        );
    });
    run_cmd(&editor, cx, r#"(switch-to-buffer "test.txt")"#);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "test.txt");
        assert!(
            !e.active.modes.minor("pr96-probe-mode"),
            "explicit disable resurrected across a buffer switch"
        );
        assert!(
            !e.active.modes.minor("pr96-idle-mode"),
            "no-op disable resurrected across a buffer switch"
        );
    });
}

#[gpui::test]
fn empty_hook_keys_drop_out_of_the_snapshot(cx: &mut TestAppContext) {
    // remove-hook retains an EMPTY key in the editor's hook table; the
    // snapshot must not publish it, or C-h v offers a hook whose page falls
    // through to "No variable named …".
    let editor = setup(cx, "hello");
    editor.update(cx, |e, cx| {
        e.publish_point();
        e.run_script_blocking(r#"(add-hook "foo-hook" 'my-setup)"#, cx);
    });
    settle(&editor, cx);
    // The C-h v picker offers non-empty `-hook` keys, but NOT other hook keys:
    // an `after-change-functions`-style name is not a variable, so offering
    // it would fall through describe-variable-show to "No variable named …".
    editor.update(cx, |e, cx| {
        e.run_script_blocking(r#"(add-hook "probe-functions" 'my-setup)"#, cx);
    });
    settle(&editor, cx);
    let offered = scheme_value(
        &editor,
        cx,
        r#"(if (member "probe-functions" (variable-list)) "yes" "no")"#,
    );
    assert_eq!(
        offered, "\"no\"",
        "non-`-hook` hook key offered by the C-h v picker"
    );
    let hooks = scheme_value(&editor, cx, "(hook-names)");
    assert!(
        hooks.contains("probe-functions"),
        "probe hook missing from snapshot: {hooks}"
    );
    let offered = scheme_value(
        &editor,
        cx,
        r#"(if (member "foo-hook" (variable-list)) "yes" "no")"#,
    );
    assert_eq!(
        offered, "\"yes\"",
        "non-empty `-hook` key missing from the C-h v picker"
    );
    editor.update(cx, |e, cx| {
        e.publish_point();
        e.run_script_blocking(r#"(remove-hook "foo-hook" 'my-setup)"#, cx);
    });
    settle(&editor, cx);
    editor.update(cx, |e, _| {
        e.publish_point();
        let names = e.script.eval("(hook-names)").unwrap().value.unwrap();
        assert!(
            !names.contains("foo-hook"),
            "empty hook key leaked into the snapshot: {names}"
        );
    });
}

#[gpui::test]
fn spell_auto_enables_for_prose_and_code_comments_on_open_file(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("macros-spell-auto-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let org_path = dir.join("notes.org");
    let md_path = dir.join("README.md");
    let txt_path = dir.join("draft.txt");
    let rs_path = dir.join("main.rs");
    let json_path = dir.join("data.json");
    std::fs::write(&org_path, "* Heading\nSome prose.\n").unwrap();
    std::fs::write(&md_path, "# Title\nSome markdown.\n").unwrap();
    std::fs::write(&txt_path, "Plain text.\n").unwrap();
    std::fs::write(&rs_path, "// a comment\nfn main() {}\n").unwrap();
    std::fs::write(&json_path, "{\"a\": 1}\n").unwrap();

    let editor = setup(cx, "");
    // Pin a no-op backend symbol so auto-enable runs deterministically on every
    // OS (even Linux/Windows CI without aspell) without touching OS XPC.
    run_cmd(&editor, cx, "(set! *spell-backend* 'test)");

    for (path, label) in [(&org_path, "org"), (&md_path, "md"), (&txt_path, "txt")] {
        editor.update(cx, |e, cx| {
            e.apply_command(EditorCommand::OpenFile(path.to_string_lossy().into()), cx);
        });
        settle(&editor, cx);
        editor.read_with(cx, |e, _| {
            assert!(
                e.active.modes.minor("spell-mode"),
                "{label} file should auto-enable spell-mode: {:?}",
                e.active.modes.names()
            );
            assert!(
                !e.active.modes.minor("spell-prog-mode"),
                "{label} file should not enable spell-prog-mode"
            );
            assert!(
                e.status.contains("Visiting"),
                "auto-enable must preserve Visiting status for {label}, got {:?}",
                e.status
            );
        });
    }

    // Code file with a Tree-sitter grammar auto-enables `spell-prog-mode`.
    editor.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::OpenFile(rs_path.to_string_lossy().into()),
            cx,
        );
    });
    settle(&editor, cx);
    editor.read_with(cx, |e, _| {
        assert!(
            e.active.modes.minor("spell-prog-mode"),
            "main.rs should auto-enable spell-prog-mode: {:?}",
            e.active.modes.names()
        );
        assert!(!e.active.modes.minor("spell-mode"));
        let ml: String = e
            .mode_line_segments()
            .iter()
            .map(|(t, _)| t.as_str())
            .collect();
        assert!(ml.contains("spell:prog"), "mode line: {ml}");
    });

    // Toggling `spell-mode` while `spell-prog-mode` is active swaps cleanly.
    run_cmd(&editor, cx, "(spell-mode)");
    editor.read_with(cx, |e, _| {
        assert!(e.active.modes.minor("spell-mode"));
        assert!(!e.active.modes.minor("spell-prog-mode"));
    });
    run_cmd(&editor, cx, "(spell-prog-mode)");
    editor.read_with(cx, |e, _| {
        assert!(e.active.modes.minor("spell-prog-mode"));
        assert!(!e.active.modes.minor("spell-mode"));
    });

    // JSON is excluded from auto spell checking.
    editor.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::OpenFile(json_path.to_string_lossy().into()),
            cx,
        );
    });
    settle(&editor, cx);
    editor.read_with(cx, |e, _| {
        assert!(!e.active.modes.minor("spell-mode"));
        assert!(!e.active.modes.minor("spell-prog-mode"));
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn spell_mode_defaults_on_for_org_mode_scratch_and_survives_fontify(cx: &mut TestAppContext) {
    // 1. `*scratch*` enters `org-mode` during startup_scripts (before spell.scm
    //    loads). `after-init-hook` enables `spell-mode` on it once init.scm has
    //    had a chance to run.
    super::test_context(cx);
    let scratch_ed = cx.new(Editor::new);
    scratch_ed.update(cx, |e, cx| {
        super::test_harness::boot_startup(e, KeyStyle::Evil, cx);
        e.run_script_blocking("(set! *spell-backend* 'test)", cx);
        // Keep *scratch* current during after-init-hook.
        e.run_script_blocking(r#"(set-option "show-welcome-screen" #f)"#, cx);
        e.run_script_blocking(r#"(set-option "startup-buffer" "scratch")"#, cx);
        e.run_after_init(cx);
    });
    settle(&scratch_ed, cx);
    scratch_ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*scratch*");
        assert_eq!(e.active.modes.major(), "org-mode");
        assert!(
            e.active.modes.minor("spell-mode"),
            "*scratch* in org-mode should auto-enable spell-mode: {:?}",
            e.active.modes.names()
        );
    });

    // Respects `(spell-auto-enable '())` set before `after-init-hook`.
    let optout_ed = cx.new(Editor::new);
    optout_ed.update(cx, |e, cx| {
        super::test_harness::boot_startup(e, KeyStyle::Evil, cx);
        e.run_script_blocking("(set! *spell-backend* 'test)", cx);
        e.run_script_blocking("(spell-auto-enable '())", cx);
        e.run_script_blocking(r#"(set-option "show-welcome-screen" #f)"#, cx);
        e.run_script_blocking(r#"(set-option "startup-buffer" "scratch")"#, cx);
        e.run_after_init(cx);
    });
    settle(&optout_ed, cx);
    optout_ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*scratch*");
        assert!(
            !e.active.modes.minor("spell-mode"),
            "opting out via (spell-auto-enable '()) must keep spell-mode off"
        );
    });

    // 2. Switching to an already-org-mode buffer (e.g. `*scratch*` after
    //    another buffer was active during startup) enables `spell-mode` once;
    //    an explicit `M-x spell-mode` off sticks across subsequent switches.
    let editor = setup(cx, "* Heading\nSome mispeled prose.\n");
    run_cmd(&editor, cx, "(set! *spell-backend* 'test)");
    run_cmd(&editor, cx, r#"(switch-to-buffer "*scratch*")"#);
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*scratch*");
        assert_eq!(e.active.modes.major(), "org-mode");
        assert!(
            e.active.modes.minor("spell-mode"),
            "switching to *scratch* (org-mode) should auto-enable spell-mode: {:?}",
            e.active.modes.names()
        );
    });
    // Explicitly turning spell-mode off sticks across buffer switches.
    run_cmd(&editor, cx, "(spell-mode)");
    editor.read_with(cx, |e, _| assert!(!e.active.modes.minor("spell-mode")));
    run_cmd(&editor, cx, r#"(switch-to-buffer "test.txt")"#);
    run_cmd(&editor, cx, r#"(switch-to-buffer "*scratch*")"#);
    editor.read_with(cx, |e, _| {
        assert!(
            !e.active.modes.minor("spell-mode"),
            "explicitly disabled spell-mode must stay off after buffer switch"
        );
    });

    // 3. `M-x org-mode` on a plain buffer enables `spell-mode`, and
    //    `org--fontify` preserves existing `spell-error` / `grammar-error`
    //    squiggles while repainting `org-*` faces.
    run_cmd(&editor, cx, r#"(switch-to-buffer "test.txt")"#);
    run_cmd(&editor, cx, "(org-mode)");
    editor.read_with(cx, |e, _| {
        assert_eq!(e.active.modes.major(), "org-mode");
        assert!(
            e.active.modes.minor("spell-mode"),
            "M-x org-mode should auto-enable spell-mode: {:?}",
            e.active.modes.names()
        );
    });
    // Paint spell/grammar overlays, then trigger `org--fontify` — both must survive.
    run_cmd(
        &editor,
        cx,
        r#"(overlay-set-face 15 23 "spell-error")
           (overlay-set-face 10 14 "grammar-error")
           (org--fontify)"#,
    );
    editor.read_with(cx, |e, _| {
        assert!(
            e.active
                .overlays
                .faces
                .iter()
                .any(|(r, f)| *r == (15..23) && f.as_ref() == "spell-error"),
            "org--fontify must preserve spell-error overlays: {:?}",
            e.active.overlays.faces
        );
        assert!(
            e.active
                .overlays
                .faces
                .iter()
                .any(|(r, f)| *r == (10..14) && f.as_ref() == "grammar-error"),
            "org--fontify must preserve grammar-error overlays: {:?}",
            e.active.overlays.faces
        );
        assert!(
            e.active
                .overlays
                .faces
                .iter()
                .any(|(_, f)| f.as_ref() == "org-level-1"),
            "org--fontify must still paint org faces: {:?}",
            e.active.overlays.faces
        );
    });
}

#[gpui::test]
fn startup_shows_welcome_by_default_and_empty_when_welcome_disabled(cx: &mut TestAppContext) {
    // 1. Default settings: `show-welcome-screen` is on so startup opens `*welcome*`,
    //    while `startup-buffer` defaults to `"empty"` so new tabs open `[No Name]`.
    super::test_context(cx);
    let welcome_ed = cx.new(Editor::new);
    welcome_ed.update(cx, |e, cx| {
        super::test_harness::boot_startup(e, KeyStyle::Emacs, cx);
        e.run_after_init(cx);
    });
    settle(&welcome_ed, cx);
    welcome_ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "*welcome*");
        assert_eq!(e.active.special.as_deref(), Some("welcome-mode"));
    });
    welcome_ed.update(cx, |e, cx| e.new_workspace_tab(cx));
    settle(&welcome_ed, cx);
    welcome_ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "[No Name]");
        assert_eq!(e.active.modes.major(), "fundamental");
    });

    // 2. Disabling `show-welcome-screen` opens the default `startup-buffer` ("empty").
    super::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        super::test_harness::boot_startup(e, KeyStyle::Emacs, cx);
        e.run_script_blocking(r#"(set-option "show-welcome-screen" #f)"#, cx);
        e.run_after_init(cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "[No Name]");
        assert_eq!(e.active.buffer.full_text(), "");
        assert_eq!(e.active.modes.major(), "fundamental");
        assert!(e.active.special.is_none());
        assert!(!e.active.modified);
        assert!(!e.active.modes.minor("spell-mode"));
    });
}

#[gpui::test]
fn welcome_startup_controls_live_update_and_dismiss_to_selected_buffer(cx: &mut TestAppContext) {
    super::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        super::test_harness::boot_startup(e, KeyStyle::Emacs, cx);
        e.run_after_init(cx);
    });
    settle(&ed, cx);

    // Initial `*welcome*` shows checked toggle, active `[empty]`, and `q for empty buffer`.
    ed.read_with(cx, |e, cx| {
        assert_eq!(e.active.name, "*welcome*");
        let text = e.active.buffer.full_text();
        assert!(text.contains("[✓] Show welcome on startup"), "{text}");
        assert!(text.contains("q for empty buffer"), "{text}");
        assert!(
            cx.global::<crate::settings::Settings>()
                .show_welcome_screen()
        );
        assert_eq!(
            cx.global::<crate::settings::Settings>().startup_buffer(),
            "empty"
        );
    });

    // Triggering the startup toggle saves `show-welcome-screen = #f` and re-renders `*welcome*` live.
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(welcome-toggle-show-on-startup)", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, cx| {
        assert!(
            !cx.global::<crate::settings::Settings>()
                .show_welcome_screen()
        );
        assert_eq!(e.active.name, "*welcome*");
        let text = e.active.buffer.full_text();
        assert!(text.contains("[ ] Show welcome on startup"), "{text}");
    });

    // Selecting Writer saves `startup-buffer = "prose"` and updates the footer hint live.
    ed.update(cx, |e, cx| {
        e.run_script_blocking(r#"(welcome-select-startup-buffer "prose" "Writer")"#, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, cx| {
        assert_eq!(
            cx.global::<crate::settings::Settings>().startup_buffer(),
            "prose"
        );
        assert_eq!(e.active.name, "*welcome*");
        let text = e.active.buffer.full_text();
        assert!(text.contains("q for Writer"), "{text}");
    });

    // Pressing `q` (`welcome-dismiss`) closes `*welcome*` and opens the selected Writer buffer.
    ed.update(cx, |e, cx| {
        e.run_script_blocking("(welcome-dismiss)", cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(
            e.active.prose.is_some(),
            "expected q to dismiss *welcome* into a Writer buffer, got {}",
            e.active.name
        );
    });
}
