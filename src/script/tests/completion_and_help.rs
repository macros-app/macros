use ropey::Rope;

use super::*;

/// `load-theme-impl` accepts both a symbol and a string, queueing the same
/// `LoadTheme` command with the bare theme name either way. (The user-facing
/// `load-theme` wrapper that adds the interactive prompt lives in core.scm.)
#[test]
fn load_theme_accepts_symbol_and_string() {
    let (engine, _rx) = ScriptEngine::new();
    for src in [
        r#"(load-theme-impl 'macros-dark)"#,
        r#"(load-theme-impl "macros-dark")"#,
    ] {
        let cmds = engine.eval(src).expect("load-theme should eval").commands;
        match cmds.as_slice() {
            [EditorCommand::LoadTheme(name)] => assert_eq!(name, "macros-dark"),
            other => panic!("{src} should queue LoadTheme(\"macros-dark\"), got {other:?}"),
        }
    }
}

/// The argument-aware completion machinery (completion.scm): the form scanner
/// finds the enclosing head + arg index, the registry resolves a producer, and
/// `theme-names` feeds the `(load-theme …)` argument completion. Exercises the
/// pure logic; the live CAPF additionally reads buffer state at completion time.
#[test]
fn arg_completion_capf_logic() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let yn = |src: &str| engine.eval(src).unwrap().value;
    // In `(load-theme 'mac…` the context is (head="load-theme", arg-index=0).
    assert_eq!(
        yn(r#"(let ((c (capf-arg-context "(load-theme 'mac")))
                (if (and c (equal? (car c) "load-theme") (= (cdr c) 0)) "y" "n"))"#)
        .as_deref(),
        Some("\"y\"")
    );
    // Typing the head itself, or being at top level, yields no arg context.
    assert_eq!(
        yn(r#"(if (capf-arg-context "(load-the") "y" "n")"#).as_deref(),
        Some("\"n\"")
    );
    assert_eq!(
        yn(r#"(if (capf-arg-context "mac") "y" "n")"#).as_deref(),
        Some("\"n\"")
    );
    // String args don't desync the counter: arg 2 of (define-key a b c…).
    assert_eq!(
        yn(
            r#"(let ((c (capf-arg-context "(define-key \"mode\" \"chord\" \"comm")))
                (if (and c (equal? (car c) "define-key") (= (cdr c) 2)) "y" "n"))"#
        )
        .as_deref(),
        Some("\"y\"")
    );
    // Symbol prefix keeps hyphens but drops the leading quote.
    assert_eq!(
        yn(r#"(if (equal? (capf-symbol-prefix "(load-theme 'macros-d") "macros-d") "y" "n")"#)
            .as_deref(),
        Some("\"y\"")
    );
    // Comments with stray parens/quotes/apostrophes don't desync the counter:
    // the `(set-face)` and unbalanced `(` and the apostrophe live in comments.
    assert_eq!(
        yn("(let ((c (capf-arg-context \"\
             ;; it's a (set-face thing with an unmatched (\n\
             (load-theme 'mac\")))\
             (if (and c (equal? (car c) \"load-theme\") (= (cdr c) 0)) \"y\" \"n\"))")
        .as_deref(),
        Some("\"y\"")
    );
    // The registry wires load-theme arg 0 to a theme-name producer.
    assert_eq!(
        yn(r#"(if (procedure? (arg-completion-lookup "load-theme" 0)) "y" "n")"#).as_deref(),
        Some("\"y\"")
    );
    assert_eq!(
        yn(r#"(if (member "macros-dark" ((arg-completion-lookup "load-theme" 0) "")) "y" "n")"#)
            .as_deref(),
        Some("\"y\"")
    );
}

/// `M-x load-theme` (no args) opens a "Load theme:" completing-read whose
/// candidates are the bundled theme names, with itself as the callback.
#[test]
fn load_theme_no_args_prompts_with_theme_candidates() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    match engine.eval("(load-theme)").unwrap().commands.as_slice() {
        [
            EditorCommand::CompletingRead {
                prompt,
                candidates,
                callback,
                ..
            },
        ] => {
            assert!(prompt.contains("theme"), "prompt was {prompt:?}");
            assert_eq!(callback, "load-theme");
            assert!(candidates.iter().any(|c| c == "macros-dark"));
            assert!(candidates.iter().any(|c| c == "macros-light"));
        }
        other => panic!("expected a CompletingRead over themes, got {other:?}"),
    }
}

/// End-to-end CAPF: with a snapshot whose buffer is `(load-theme 'ma` and
/// point at end, `arg-completion-capf` reads `(point)`/`(buffer-substring)`
/// and returns the theme names — the path the editor's auto-complete drives.
#[test]
fn arg_completion_capf_returns_themes_from_snapshot() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let text = "(load-theme 'ma";
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str(text),
        point: text.len(),
        ..Default::default()
    });
    // The CAPF ignores its prefix arg and computes from buffer state.
    let v = engine
        .eval(r#"(arg-completion-capf "ma")"#)
        .unwrap()
        .value
        .unwrap_or_default();
    assert!(
        v.contains("macros-dark") && v.contains("macros-light"),
        "CAPF should return theme names, got: {v}"
    );
}

/// language-modes.scm generates an `<id>-mode` command per bundled grammar:
/// each is M-x discoverable AND callable (the `eval`'d define persists),
/// and invoking it switches the buffer's major mode. Scheme is excluded (it
/// has the richer steel-mode / macros-steel-mode commands).
#[test]
fn language_modes_are_generated_for_every_grammar() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    for lang in highlights::highlight::BUNDLED_LANGUAGES {
        let cmd = format!("{lang}-mode");
        if *lang == "scheme" {
            // Excluded: no generated scheme-mode (steel-mode covers it).
            assert_eq!(
                engine
                    .eval(&format!(
                        r#"(if (member "{cmd}" *interactive-commands*) "y" "n")"#
                    ))
                    .unwrap()
                    .value
                    .as_deref(),
                Some("\"n\""),
                "scheme-mode should not be generated"
            );
            continue;
        }
        // Registered for M-x.
        assert_eq!(
            engine
                .eval(&format!(
                    r#"(if (member "{cmd}" *interactive-commands*) "y" "n")"#
                ))
                .unwrap()
                .value
                .as_deref(),
            Some("\"y\""),
            "{cmd} is not registered for M-x"
        );
        // Callable, and switches the major mode to the language id.
        let commands = engine.eval(&format!("({cmd})")).unwrap().commands;
        assert!(
            commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetMajorMode(m) if m == lang)),
            "({cmd}) did not enqueue SetMajorMode({lang}): {commands:?}"
        );
    }
}

/// `package-install`'s URL→name derivation and quoted-symbol option parsing.
/// The doc index powers discoverability: built-ins carry a source location,
/// `index-doc-file` folds a freshly loaded package's documented defines in,
/// and `helm-apropos`'s live filter matches on doc text — not just names.
#[test]
fn doc_index_locates_builtins_and_indexes_packages() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script failed to load");
    }
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();

    // A built-in resolves to its source file + a 1-based line.
    assert_eq!(v(r#"(null? (function-source "save-excursion"))"#), "#f");
    assert_eq!(
        v(r#"(ends-with? (car (function-source "save-excursion")) ".scm")"#),
        "#t"
    );
    assert_eq!(
        v(r#"(> (cadr (function-source "save-excursion")) 0)"#),
        "#t"
    );
    // An unknown name has no location.
    assert_eq!(v(r#"(null? (function-source "no-such-fn-xyz"))"#), "#t");

    // A package file on disk: index it, then its commented define is both
    // documented and locatable — exactly what pkg--load does at load time.
    let dir = std::env::temp_dir().join(format!("macros-docidx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pkg.scm");
    std::fs::write(
        &file,
        ";; Set the editor font size to N points.\n(define (pkg-font-size n) n)\n",
    )
    .unwrap();
    let path = file.to_string_lossy().replace('"', "\\\"");

    // Before indexing: unknown.
    assert_eq!(v(r#"(function-doc "pkg-font-size")"#), "\"\"");

    engine
        .eval(&format!(r#"(index-doc-file "{path}")"#))
        .unwrap();

    // After indexing: doc + source location both present.
    assert_eq!(
        v(r#"(function-doc "pkg-font-size")"#),
        "\"Set the editor font size to N points.\""
    );
    assert_eq!(
        v(&format!(
            r#"(equal? (car (function-source "pkg-font-size")) "{path}")"#
        )),
        "#t"
    );

    // The live picker filters on doc text: searching "font size" surfaces the
    // package fn even though its NAME doesn't contain that phrase. Candidates
    // are `(name summary)` pairs, so map to the bare name before checking.
    assert_eq!(
        v(r#"(if (member "pkg-font-size"
                        (map (lambda (c) (if (list? c) (car c) c))
                             (helm-apropos-candidates "font size")))
                 #t #f)"#),
        "#t"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Matching is multi-word (order-independent), tolerates a plural query
/// word, and options are in the index — so the natural "font size" query
/// finds the `font-size` option even though it is not a `(define …)`.
#[test]
fn helm_apropos_matching_is_multiword_and_covers_options() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script failed to load");
    }
    // #t iff `name` is among the candidate names for `query`.
    let finds = |query: &str, name: &str| {
        engine
            .eval(&format!(
                r#"(if (member "{name}"
                              (map (lambda (c) (if (list? c) (car c) c))
                                   (helm-apropos-candidates "{query}")))
                      #t #f)"#
            ))
            .unwrap()
            .value
            .unwrap()
    };

    // Options are searchable, and the natural query resolves to the key.
    assert_eq!(
        engine
            .eval(r#"(if (member "font-size" (option-list)) #t #f)"#)
            .unwrap()
            .value
            .unwrap(),
        "#t"
    );
    assert_eq!(finds("font size", "font-size"), "#t");
    // Word order doesn't matter.
    assert_eq!(finds("size font", "font-size"), "#t");
    // A plural query word still finds the singular in the key.
    assert_eq!(finds("font sizes", "font-size"), "#t");
    // A word that appears in neither name nor doc excludes the candidate.
    assert_eq!(finds("font orange", "font-size"), "#f");
}

/// describe-function / describe-variable scopes: `function-list` is every
/// top-level define (functions AND `*star*` variables AND options), so the
/// function picker filters to non-variable, non-option names while the
/// variable picker keeps star-globals and options.
#[test]
fn help_pick_scope_functions_exclude_variables_and_options() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script failed to load");
    }
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();

    // Precondition: the doc index mixes functions and `*star*` variables
    // (options are NOT in the index — they only join via `option-list`).
    assert_eq!(
        v(r#"(if (member "*recentf*" (function-list)) #t #f)"#),
        "#t"
    );
    assert_eq!(
        v(r#"(if (member "sort-strings" (function-list)) #t #f)"#),
        "#t"
    );

    // The function picker: no star-variables, no options, but real fns stay.
    assert_eq!(
        v(r#"(if (member "*recentf*" (function-candidates)) #t #f)"#),
        "#f"
    );
    assert_eq!(
        v(r#"(if (member "font-size" (function-candidates)) #t #f)"#),
        "#f"
    );
    assert_eq!(
        v(r#"(if (member "sort-strings" (function-candidates)) #t #f)"#),
        "#t"
    );

    // The variable picker: star-globals and options in, functions out.
    assert_eq!(
        v(r#"(if (member "*recentf*" (variable-list)) #t #f)"#),
        "#t"
    );
    assert_eq!(
        v(r#"(if (member "font-size" (variable-list)) #t #f)"#),
        "#t"
    );
    assert_eq!(
        v(r#"(if (member "sort-strings" (variable-list)) #t #f)"#),
        "#f"
    );

    // Belt and braces: the two scopes are disjoint.
    assert_eq!(
        v(
            r#"(if (null? (filter (lambda (n) (member n (variable-list))) (function-candidates))) #t #f)"#
        ),
        "#t"
    );
}

mod helm_lib {
    use super::*;
    #[test]
    fn helm_occur_and_imenu_helpers() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        // imenu name extraction across a few languages.
        assert_eq!(v(r#"(imenu-name "(define (foo x) ...)")"#), "\"foo\"");
        assert_eq!(v(r#"(imenu-name "fn bar() {")"#), "\"bar\"");
        assert_eq!(v(r#"(imenu-name "def baz(self):")"#), "\"baz\"");
        assert_eq!(v(r#"(imenu-name "class Qux:")"#), "\"Qux\"");
        assert_eq!(
            v(r#"(imenu-name "pub async fn café_handler() {")"#),
            "\"café_handler\""
        );
        assert_eq!(
            v(r#"(imenu-name "pub(crate) struct CaféStruct {")"#),
            "\"CaféStruct\""
        );
        assert_eq!(
            v(r#"(imenu-name "export async function handleItem() {")"#),
            "\"handleItem\""
        );
        assert_eq!(
            v(r#"(imenu-name "async def fetch_data():")"#),
            "\"fetch_data\""
        );
        assert_eq!(
            v(r#"(imenu-name "(define-command (my-cmd) ...)")"#),
            "\"my-cmd\""
        );
        assert_eq!(
            v(r#"(if (imenu-name "   x = 1") "hit" "none")"#),
            "\"none\""
        );
        // Occur rows are numbered 1-based like the gutter; picking "3: …"
        // lands on 0-based line 2.
        let cmds = engine
            .eval(r#"(helm-occur-goto "3: x = 1")"#)
            .unwrap()
            .commands;
        assert!(
            matches!(cmds.as_slice(), [EditorCommand::GotoLine(2)]),
            "{cmds:?}"
        );
        // new commands registered for M-x.
        for c in [
            "helm-buffers-list",
            "helm-mini",
            "list-buffers",
            "helm-recentf",
            "helm-occur",
            "helm-imenu",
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
}

mod diagnostics_lib {
    use super::*;
    #[test]
    fn list_and_navigation_logic() {
        let (engine, _rx) = ScriptEngine::new();
        engine
            .eval(include_str!("../../../scheme/core.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/diagnostics.scm"))
            .unwrap();
        // next-error/previous-error are the unified dispatchers in shell.scm; with
        // no compile run, *next-error-source* stays "diagnostics" so they route here.
        engine
            .eval(include_str!("../../../scheme/lib-async.scm"))
            .unwrap();
        engine
            .eval(include_str!("../../../scheme/shell.scm"))
            .unwrap();
        // Inject diagnostics through the snapshot — the real primitive path.
        engine.set_snapshot(EditorSnapshot {
            line: 0,
            diagnostics: vec![
                "5\t2\terror\tunbound x".into(),
                "10\t0\twarning\tunused y".into(),
            ],
            ..Default::default()
        });
        // Parsing: leading number is the 0-based source line.
        assert_eq!(
            engine
                .eval(r#"(diag-line-of "5\t2\terror\tx")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("5")
        );
        // next-error from line 0 jumps to the nearest below (5).
        assert!(matches!(
            engine.eval("(next-error)").unwrap().commands.as_slice(),
            [EditorCommand::GotoLine(5)]
        ));
        // previous-error from line 0 has nothing above → a message, no jump.
        assert!(matches!(
            engine.eval("(previous-error)").unwrap().commands.as_slice(),
            [EditorCommand::Message(_)]
        ));
        // The list buffer renders one row per diagnostic (header + blank + 2).
        match engine
            .eval("(list-diagnostics)")
            .unwrap()
            .commands
            .as_slice()
        {
            [
                EditorCommand::RenderBuffer {
                    name,
                    text,
                    quiet: false,
                    ..
                },
            ] => {
                assert_eq!(name, "*diagnostics*");
                assert!(
                    text.contains("6:3  error: unbound x"),
                    "1-based display, got:\n{text}"
                );
                assert!(text.contains("11:1  warning: unused y"));
            }
            other => panic!("expected RenderBuffer, got {other:?}"),
        }
    }
}

mod section_lib {
    use super::*;

    /// Build a two-level section tree and assert the rendered text, the
    /// point→section lookup, and the fold-toggle/default-collapsed logic.
    #[test]
    fn sections_render_navigate_and_fold() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

        engine
            .eval(
                r#"(begin
                     (section-begin)
                     (section-line "Head" "h")
                     (section-open 'files "Files (2)" "h")
                     (section-line "  a.txt")
                     (section-line "  b.txt")
                     (section-close 'files))"#,
            )
            .unwrap();

        // Rendering emits a read-only buffer with the accumulated text (followed
        // by the overlay/fold commands that section-apply-overlays queues).
        let cmds = engine
            .eval(r#"(section-render "*sec*" "sec-mode")"#)
            .unwrap()
            .commands;
        let render = cmds
            .iter()
            .find_map(|c| match c {
                EditorCommand::RenderBuffer {
                    name, mode, text, ..
                } => Some((name, mode, text)),
                _ => None,
            })
            .expect("a RenderBuffer command");
        assert_eq!(render.0, "*sec*");
        assert_eq!(render.1, "sec-mode");
        assert_eq!(render.2, "Head\nFiles (2)\n  a.txt\n  b.txt");

        // Heading is line 1; its body covers lines 2..4. Lookups resolve to the id.
        assert_eq!(v("(section-id (section-at-line 1))"), "files");
        assert_eq!(v("(section-id (section-at-line 3))"), "files");
        assert_eq!(v("(if (section-at-line 0) \"hit\" \"miss\")"), "\"miss\""); // the Head line

        // Default-expanded: nothing folded until toggled.
        assert_eq!(v("(section-folded? 'files)"), "#f");
        engine
            .eval("(set! *section-toggled* (list 'files))")
            .unwrap();
        assert_eq!(v("(section-folded? 'files)"), "#t");

        // With default-collapsed, the meaning of a toggle flips.
        engine.eval("(section-default-collapsed! #t)").unwrap();
        engine.eval("(set! *section-toggled* '())").unwrap();
        assert_eq!(v("(section-folded? 'files)"), "#t");
    }
}

mod tabulated_lib {
    use super::*;

    /// A tabulated render pads columns and emits a header face; sorting reorders
    /// the body rows.
    #[test]
    fn tabulated_formats_and_sorts() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

        // Column padding: "ab" in a width-4 column, then a flexible last column.
        assert_eq!(
            v(r#"(tabulated-format (list "ab" "c") (list 4 #f))"#),
            "\"ab   c\""
        );

        let render = engine
            .eval(
                r#"(tabulated-render "*tab*" "tab-mode"
                     (list (list "Name" 6) (list "V" #f))
                     (list (list 'b (list "bbb" "2")) (list 'a (list "aaa" "1")))
                     (lambda (id) (message "x")))"#,
            )
            .unwrap();
        match render.commands.as_slice() {
            [
                EditorCommand::RenderBuffer {
                    text, line_faces, ..
                },
            ] => {
                // Header line + unsorted rows (b before a), columns aligned.
                assert_eq!(text, "Name   V\nbbb    2\naaa    1");
                assert_eq!(line_faces, &[(0, "tabulated-header".to_string())]);
            }
            other => panic!("expected one RenderBuffer, got {other:?}"),
        }

        // The sort helper orders rows by a column's cell (ascending), and the
        // descending flag reverses it. (The interactive `tabulated-sort` command
        // drives this off the active buffer, which a headless engine lacks.)
        assert_eq!(
            v(r#"(map (lambda (r) (symbol->string (car r)))
                   (tabulated-sort-rows
                     (list (list 'b (list "bbb" "2")) (list 'a (list "aaa" "1"))) 0 #f))"#),
            "(\"a\" \"b\")"
        );
        assert_eq!(
            v(r#"(map (lambda (r) (symbol->string (car r)))
                   (tabulated-sort-rows
                     (list (list 'b (list "bbb" "2")) (list 'a (list "aaa" "1"))) 0 #t))"#),
            "(\"b\" \"a\")"
        );
    }
}

mod capf_lib {
    use super::*;

    /// The bundled dabbrev CAPF is registered, tokenizes buffer words, and
    /// declines on too-short prefixes.
    #[test]
    fn dabbrev_capf_helpers() {
        let (engine, _rx) = ScriptEngine::new();
        let mut registered = false;
        for src in crate::runtime::startup_scripts() {
            let out = engine.eval(src).unwrap();
            registered |= out
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::AddCapf(f) if f == "dabbrev-capf"));
        }
        assert!(registered, "completion.scm should register dabbrev-capf");

        let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
        // Word tokenizer splits on non-word chars, keeping _ and -.
        assert_eq!(
            v(r#"(capf-buffer-words "foo bar, foo_baz qux-1")"#),
            "(\"foo\" \"bar\" \"foo_baz\" \"qux-1\")"
        );
        assert_eq!(
            v(r#"(capf-buffer-words "fn café_fn() { let naïve_var = 1; }")"#),
            "(\"fn\" \"café_fn\" \"let\" \"naïve_var\" \"1\")"
        );
        // Dedup preserves first-seen order.
        assert_eq!(
            v(r#"(dedup (list "a" "b" "a" "c" "b"))"#),
            "(\"a\" \"b\" \"c\")"
        );
        // An empty prefix is declined; a single character is enough to offer.
        assert_eq!(v(r#"(dabbrev-capf "")"#), "()");
    }
}
