use ropey::Rope;

use super::helpers::load_with_deps;
use super::*;

mod abbrev_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "abbrev");
        // Tests exercise interactive semantics; the init phase (defines
        // becoming :system) has its own tests below.
        engine.eval("(set! *abbrev--init-phase* #f)").unwrap();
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
    fn define_global_abbrev_lands_in_the_global_table() {
        let engine = engine();
        assert_eq!(
            v(&engine, r#"(define-global-abbrev "teh" "the")"#),
            "\"teh\""
        );
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "teh" 'global-abbrev-table)))"#
            ),
            "\"the\""
        );
        // Plain user abbrev: not system, so it round-trips to the abbrev file.
        assert_eq!(
            v(
                &engine,
                r#"(abbrev--entry-form "global-abbrev-table" "teh" (abbrev-symbol "teh" 'global-abbrev-table))"#
            ),
            "\"(define-abbrev 'global-abbrev-table \\\"teh\\\" \\\"the\\\" #f)\""
        );
    }

    #[test]
    fn system_abbrev_does_not_overwrite_user_abbrev_unless_force() {
        let engine = engine();
        // User defines first.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "x" "user-expansion")"#)
            .unwrap();
        // A plain system abbrev must NOT clobber it.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "x" "system-expansion" #f '(:system #t))"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "x" 'global-abbrev-table)))"#
            ),
            "\"user-expansion\""
        );
        // :system 'force overrides the user's abbrev.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "x" "forced" #f '(:system 'force))"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "x" 'global-abbrev-table)))"#
            ),
            "\"forced\""
        );
        // 'force is stored as #t (the force value itself is not kept).
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'system (abbrev-symbol "x" 'global-abbrev-table)))"#
            ),
            "#t"
        );
    }

    #[test]
    fn system_abbrevs_are_excluded_from_the_saved_file() {
        let engine = engine();
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "sys" "s" #f '(:system #t))"#)
            .unwrap();
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "usr" "u")"#)
            .unwrap();
        let file = v(&engine, r#"(abbrev--serialize)"#);
        assert!(
            file.contains(r#"(define-abbrev 'global-abbrev-table \"usr\""#),
            "{file}"
        );
        assert!(
            !file.contains(r#"\"sys\""#),
            "system abbrev leaked into file: {file}"
        );
        assert!(file.contains(";; system abbrev (not saved):"), "{file}");
    }

    #[test]
    fn define_abbrev_table_definitions_are_system_by_default() {
        let engine = engine();
        engine
            .eval(r#"(define-abbrev-table 'rust-mode-abbrev-table '(("fnr" "fn rec"))) "#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'system (abbrev-symbol "fnr" 'rust-mode-abbrev-table)))"#
            ),
            "#t"
        );
        // …and a definition naming its own :system keeps that value.
        engine
            .eval(
                r#"(define-abbrev-table 'go-mode-abbrev-table
                    '(("gom" "module" #f (:system #f))))"#,
            )
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'system (abbrev-symbol "gom" 'go-mode-abbrev-table)))"#
            ),
            "#f"
        );
    }

    #[test]
    fn escape_round_trips_carriage_return_and_other_control_chars() {
        let engine = engine();
        // \r and friends all become \u{hex}; escapes (steel's lexer reads
        // them), so the serialization can never contain a raw control byte.
        assert_eq!(v(&engine, r#"(abbrev--escape "a\rb")"#), r#""a\\u{d};b""#);
        assert_eq!(v(&engine, r#"(abbrev--escape "x\tyz")"#), r#""x\\u{9};yz""#);
    }

    #[test]
    fn skipped_system_redefinition_messages() {
        let engine = engine();
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "m" "user")"#)
            .unwrap();
        let out = engine
            .eval(r#"(define-abbrev 'global-abbrev-table "m" "system" #f '(:system #t))"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m.contains("skipped"))),
            "expected a skip message: {:?}",
            out.commands
        );
        // …and the user's abbrev still wins.
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "m" 'global-abbrev-table)))"#
            ),
            "\"user\""
        );
    }

    #[test]
    fn save_never_creates_a_comment_only_file_but_overwrites_an_existing_one() {
        let engine = engine();
        let dir = std::env::temp_dir().join(format!("abbrev-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("abbrevs.scm");
        engine
            .eval(&format!(r#"(set-abbrev-file-name {:?})"#, file))
            .unwrap();
        // Only a system abbrev → serialization is just a ;; comment → no save.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "sys" "s" #f '(:system #t))"#)
            .unwrap();
        engine.eval(r#"(abbrev--save)"#).unwrap();
        assert!(
            !file.exists(),
            "comment-only serialization must not be written"
        );
        // A user abbrev flips it to a real save.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "usr" "u")"#)
            .unwrap();
        engine.eval(r#"(abbrev--save)"#).unwrap();
        let contents = std::fs::read_to_string(&file).unwrap();
        assert!(
            contents.contains("(define-abbrev 'global-abbrev-table"),
            "{contents}"
        );
        // Undefining the last user abbrev must clear the stale entry from the
        // existing file (comment-only serialization still overwrites it)…
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "usr" #f)"#)
            .unwrap();
        engine.eval(r#"(abbrev--save)"#).unwrap();
        let contents = std::fs::read_to_string(&file).unwrap();
        assert!(
            !contents.contains("(define-abbrev"),
            "stale entry survived the save: {contents}"
        );
        // …but an existing file IS rewritten (comment-only serialization overwrites).
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abbrev_mode_toggles_per_buffer_with_a_lighter() {
        let engine = engine();
        // Off by default; the CAPF declines.
        assert_eq!(v(&engine, "(abbrev--on?)"), "#f");
        assert_eq!(v(&engine, r#"(abbrev-capf "te")"#), "()");
        // The mode stack is the truth: enabling queues EnableMinorMode (the
        // " abbrev" lighter renders from the stack entry).
        let out = engine.eval("(abbrev-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "abbrev-mode")),
            "{:?}",
            out.commands
        );
        // Once the editor publishes the entry, the mode reads as on…
        engine.set_snapshot(EditorSnapshot {
            minor_modes: "abbrev-mode".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(abbrev--on?)"), "#t");
        // …and toggling again removes the stack entry.
        let out = engine.eval("(abbrev-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::DisableMinorMode(n) if n == "abbrev-mode")),
            "{:?}",
            out.commands
        );
    }

    #[test]
    fn abbrev_mode_default_is_the_init_value() {
        let engine = engine();
        // The Emacs "enable by default in all buffers" path re-registers the
        // mode with :init-value #t (the editor pushes it at each buffer's
        // first activation) — and touches no buffer's stack directly.
        let out = engine.eval(r#"(set-abbrev-mode-default #t)"#).unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RegisterMinorMode { name, lighter, init_value: true, global: false }
                    if name == "abbrev-mode" && lighter == " abbrev"
            )),
            "{:?}",
            out.commands
        );
        assert!(
            !out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::EnableMinorMode(_) | EditorCommand::DisableMinorMode(_)
            )),
            "{:?}",
            out.commands
        );
        let out = engine.eval(r#"(set-abbrev-mode-default #f)"#).unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RegisterMinorMode { name, init_value: false, .. }
                    if name == "abbrev-mode"
            )),
            "{:?}",
            out.commands
        );
    }

    #[test]
    fn define_abbrev_nil_undefines() {
        let engine = engine();
        engine
            .eval(r#"(define-global-abbrev "teh" "the")"#)
            .unwrap();
        let out = engine
            .eval(r#"(define-abbrev 'global-abbrev-table "teh" #f)"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(abbrev-symbol "teh" 'global-abbrev-table)"#),
            "#f"
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m.contains("Undefined"))),
            "{:?}",
            out.commands
        );
    }

    #[test]
    fn expansions_record_last_for_unexpand_and_prefix_mark_state() {
        let engine = engine();
        // abbrev--expand-at records (word exp start buffer) — unexpand's data,
        // scoped to the expanding buffer.
        engine
            .eval(r#"(abbrev--expand-at 0 3 "teh" "the" #f)"#)
            .unwrap();
        assert_eq!(v(&engine, r#"(nth *abbrev-last* 0)"#), r#""teh""#);
        assert_eq!(v(&engine, r#"(nth *abbrev-last* 1)"#), r#""the""#);
        assert_eq!(v(&engine, r#"(nth *abbrev-last* 2)"#), "0");
        assert_eq!(
            v(
                &engine,
                r#"(string=? (nth *abbrev-last* 3) (current-buffer))"#
            ),
            "#t"
        );
        // The prefix mark is armed by abbrev-prefix-mark (a hyphen insert is
        // queued), tagged with its buffer, and consumed on expand.
        let out = engine.eval(r#"(abbrev-prefix-mark)"#).unwrap();
        assert_eq!(v(&engine, r#"(nth *abbrev--prefix-mark* 0)"#), "0");
        assert_eq!(
            v(
                &engine,
                r#"(string=? (nth *abbrev--prefix-mark* 1) (current-buffer))"#
            ),
            "#t"
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Insert(t) if t == "-")),
            "{:?}",
            out.commands
        );
    }

    #[test]
    fn lookup_case_folds_like_emacs_unless_case_fixed() {
        let engine = engine();
        engine
            .eval(r#"(define-global-abbrev "teh" "the")"#)
            .unwrap();
        // TEH / Teh look up the stored lower-case abbrev (Emacs's
        // abbrev--symbol case folding); the case rules then shape it.
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "TEH" 'global-abbrev-table)))"#
            ),
            "\"the\""
        );
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "Teh" 'global-abbrev-table)))"#
            ),
            "\"the\""
        );
        // A :case-fixed entry demands an exact match.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "Aaa" "exact" #f '(:case-fixed #t))"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "Aaa" 'global-abbrev-table)))"#
            ),
            "\"exact\""
        );
        assert_eq!(
            v(&engine, r#"(abbrev-symbol "AAA" 'global-abbrev-table)"#),
            "#f"
        );
    }

    #[test]
    fn local_table_name_normalizes_the_bare_language_name() {
        let engine = engine();
        // `major-mode` returns the bare language name ("rust"), and the docs
        // define `rust-mode-abbrev-table` — so the mode table must gain
        // `-mode-abbrev-table`, not just `-abbrev-table`.
        assert_eq!(
            v(&engine, r#"(abbrev--local-table-name "rust")"#),
            r#""rust-mode-abbrev-table""#
        );
        // A name already ending in -mode just gains -abbrev-table; a full
        // table name passes through.
        assert_eq!(
            v(&engine, r#"(abbrev--local-table-name "rust-mode")"#),
            r#""rust-mode-abbrev-table""#
        );
        assert_eq!(
            v(
                &engine,
                r#"(abbrev--local-table-name 'rust-mode-abbrev-table)"#
            ),
            r#""rust-mode-abbrev-table""#
        );
    }

    #[test]
    fn abbrev_symbol_without_a_table_uses_the_major_mode_table() {
        let engine = engine();
        engine
            .eval(r#"(define-global-abbrev "teh" "the")"#)
            .unwrap();
        // No explicit table: the chain is walked (empty major-mode here just
        // means no local table) and the global table answers.
        assert_eq!(
            v(&engine, r#"(cdr (assoc 'expansion (abbrev-symbol "teh")))"#),
            "\"the\""
        );
        // The mode table named from the bare language name is consulted
        // before the global one.
        engine
            .eval(r#"(define-abbrev 'rust-mode-abbrev-table "teh" "fn rec")"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "teh" 'rust)))"#
            ),
            "\"fn rec\""
        );
    }

    #[test]
    fn table_chain_walks_parents_then_global() {
        let engine = engine();
        engine
            .eval(
                r#"(define-abbrev-table 'prog-mode-abbrev-table '()
                #f '(:parents '()))
               (define-abbrev-table 'rust-mode-abbrev-table '()
                #f '(:parents '(prog-mode-abbrev-table)))"#,
            )
            .unwrap();
        assert_eq!(
            v(&engine, r#"(abbrev--table-chain 'rust)"#),
            r#"("rust-mode-abbrev-table" "prog-mode-abbrev-table" "global-abbrev-table")"#
        );
        // abbrev-symbol resolves through the chain…
        engine
            .eval(r#"(define-abbrev 'prog-mode-abbrev-table "anc" "ancestor")"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "anc" 'rust)))"#
            ),
            "\"ancestor\""
        );
        // …and so does the completion source (which reads the buffer's
        // major-mode; the test engine's snapshot names it "rust").
        engine.set_snapshot(EditorSnapshot {
            major_mode: "rust".into(),
            minor_modes: "abbrev-mode".into(),
            ..Default::default()
        });
        assert_eq!(
            v(&engine, r#"(abbrev-capf "an")"#),
            r#"(("anc" "ancestor"))"#
        );
    }

    #[test]
    fn init_phase_defines_become_system_until_after_init() {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "abbrev");
        // Bundled scripts + init.scm run with the phase on: plain defines are
        // system abbrevs (never saved), unless they name their own :system.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "a" "auto")"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'system (abbrev-symbol "a" 'global-abbrev-table)))"#
            ),
            "#t"
        );
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "b" "explicit" #f '(:system #f))"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'system (abbrev-symbol "b" 'global-abbrev-table)))"#
            ),
            "#f"
        );
        // after-init-hook ends the phase (no saved file here)…
        engine
            .eval(r#"(set-abbrev-file-name "/nonexistent-abbrev-test.scm")"#)
            .unwrap();
        engine.eval(r#"(abbrev--after-init)"#).unwrap();
        assert_eq!(v(&engine, "*abbrev--init-phase*"), "#f");
        // …and defines from then on are user abbrevs.
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "c" "user")"#)
            .unwrap();
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'system (abbrev-symbol "c" 'global-abbrev-table)))"#
            ),
            "#f"
        );
    }

    #[test]
    fn loading_abbrev_registers_the_after_init_hook() {
        let (engine, _rx) = ScriptEngine::new();
        let out = load_with_deps(&engine, "abbrev");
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

    #[test]
    fn saved_abbrev_file_round_trips_through_after_init() {
        let engine = engine();
        // PID alone would collide if another abbrev test copied this pattern
        // (cargo runs tests in threads within one process); line!() is unique.
        let dir =
            std::env::temp_dir().join(format!("abbrev-load-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Removes the dir even when an assert panics.
        struct DirGuard(std::path::PathBuf);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = DirGuard(dir.clone());
        let file = dir.join("abbrevs.scm");
        engine
            .eval(&format!(r#"(set-abbrev-file-name {:?})"#, file))
            .unwrap();
        engine
            .eval(r#"(define-global-abbrev "rtd" "round trip")"#)
            .unwrap();
        engine.eval(r#"(abbrev--save)"#).unwrap();
        // Simulate the next startup: fresh tables, init phase on, file read
        // back by the after-init hook.
        engine
            .eval(
                r#"(set! *abbrev-tables* (hash))
               (set! *abbrev--init-phase* #t)
               (abbrev--after-init)"#,
            )
            .unwrap();
        assert_eq!(v(&engine, "*abbrev--init-phase*"), "#f");
        assert_eq!(
            v(
                &engine,
                r#"(cdr (assoc 'expansion (abbrev-symbol "rtd" 'global-abbrev-table)))"#
            ),
            "\"round trip\""
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabling_insert_exit_restores_the_previous_escape_binding() {
        let engine = engine();
        engine
            .eval(
                r#"(define-key "evil-insert" "escape" "my-own-exit")
               (set-abbrev-expand-on-insert-exit #t)"#,
            )
            .unwrap();
        assert_eq!(
            v(&engine, r#"(key-binding "evil-insert" "escape")"#),
            r#""abbrev--evil-insert-exit""#
        );
        engine
            .eval(r#"(set-abbrev-expand-on-insert-exit #f)"#)
            .unwrap();
        // The user's own binding comes back — not a hard-coded state exit.
        assert_eq!(
            v(&engine, r#"(key-binding "evil-insert" "escape")"#),
            r#""my-own-exit""#
        );
        // With nothing previously bound, the plain state exit is restored.
        engine
            .eval(r#"(set-abbrev-expand-on-insert-exit #t)"#)
            .unwrap();
        engine
            .eval(r#"(define-key "helix-insert" "escape" "")"#)
            .unwrap();
        engine
            .eval(r#"(set-abbrev-expand-on-insert-exit #f)"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(key-binding "helix-insert" "escape")"#),
            r#""helix-normal-state""#
        );
    }

    /// Snapshot with TEXT (byte POINT at its end) in the abbrev test engine.
    fn snapshot_with(engine: &ScriptEngine, text: &str) {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point: text.len(),
            line: 0,
            ..Default::default()
        });
    }

    fn edits(out: &EvalResult) -> bool {
        out.commands.iter().any(|c| {
            matches!(
                c,
                EditorCommand::DeleteRegion { .. } | EditorCommand::Insert(_)
            )
        })
    }

    /// The (start, end, expansion) of an expansion's queued edit pair.
    fn expand_edits(out: &EvalResult) -> (usize, usize, String) {
        let span = out
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::DeleteRegion { start, end } => Some((*start, *end)),
                _ => None,
            })
            .expect("a DeleteRegion");
        let text = out
            .commands
            .iter()
            .find_map(|c| match c {
                EditorCommand::Insert(t) => Some(t.clone()),
                _ => None,
            })
            .expect("an Insert");
        (span.0, span.1, text)
    }

    #[test]
    fn ts_context_abbrev_never_expands_without_a_grammar() {
        let engine = engine();
        engine
            .eval(
                r#"(define-abbrev 'global-abbrev-table "tsa" "expanded" #f '(:ts-context "comment"))
               (define-global-abbrev "tsb" "expanded")"#,
            )
            .unwrap();
        // Grammar-less buffer (no tree-sitter here): the :ts-context abbrev
        // declines — the documented degradation — its sibling expands.
        // Manual expansion: expand-abbrev runs the same predicate chain with
        // point right after the word (no terminator typed).
        snapshot_with(&engine, "tsa");
        assert!(!edits(&engine.eval("(expand-abbrev)").unwrap()));
        snapshot_with(&engine, "tsb");
        assert!(edits(&engine.eval("(expand-abbrev)").unwrap()));
    }

    #[test]
    fn unexpand_restores_the_abbrev_text_in_its_buffer() {
        let engine = engine();
        snapshot_with(&engine, "the");
        engine
            .eval(r#"(abbrev--expand-at 0 3 "teh" "the" #f)"#)
            .unwrap();
        let out = engine.eval("(unexpand-abbrev)").unwrap();
        assert_eq!(expand_edits(&out), (0, 3, "teh".to_string()));
        assert_eq!(v(&engine, "*abbrev-last*"), "#f");
        // A second unexpand has nothing to undo.
        let out = engine.eval("(unexpand-abbrev)").unwrap();
        assert!(!edits(&out), "{:?}", out.commands);
    }

    #[test]
    fn prefix_mark_is_consumed_on_expand() {
        let engine = engine();
        engine
            .eval(r#"(define-global-abbrev "teh" "the")"#)
            .unwrap();
        // "the -teh" — the mark sits on the hyphen at byte 4; nothing typed
        // after it would fall back, but here the abbrev follows the hyphen.
        snapshot_with(&engine, "x -teh");
        engine
            .eval(r#"(set! *abbrev--prefix-mark* (list 2 (current-buffer)))"#)
            .unwrap();
        let out = engine.eval("(expand-abbrev)").unwrap();
        // The mark is consumed…
        assert_eq!(v(&engine, "*abbrev--prefix-mark*"), "#f");
        // …and the queued edit replaces the hyphen AND the abbrev (2..6),
        // leaving the prefix: "x the".
        assert_eq!(expand_edits(&out), (2, 6, "the".to_string()));
    }

    #[test]
    fn define_abbrev_nil_message_only_when_something_was_defined() {
        let engine = engine();
        // Undefining a name that never existed: no announcement.
        let out = engine
            .eval(r#"(define-abbrev 'global-abbrev-table "nope" #f)"#)
            .unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m.contains("Undefined"))),
            "{:?}",
            out.commands
        );
        // A real undefinition still announces.
        engine
            .eval(r#"(define-global-abbrev "teh" "the")"#)
            .unwrap();
        let out = engine
            .eval(r#"(define-abbrev 'global-abbrev-table "teh" #f)"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m.contains("Undefined"))),
            "{:?}",
            out.commands
        );
    }
}

mod minor_mode_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        engine
    }

    fn v(engine: &ScriptEngine, expr: &str) -> String {
        engine.eval(expr).unwrap().value.unwrap()
    }

    #[test]
    fn minor_mode_expansion_defines_no_hook_decoy() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        // define-minor-mode no longer defines an inert NAME-hook binding:
        // evaluating it errors as an unbound identifier.
        let r = engine.eval("test-hook");
        assert!(
            r.is_err(),
            "NAME-hook decoy is back: evaluating it returned {:?}",
            r.map(|res| res.value)
        );
        // ...and describe-variable can render the live hook registrations:
        // the hook-listing primitive exists and returns the empty list for an
        // unregistered hook.
        assert_eq!(
            v(&engine, r#"(hook-registered-functions "foo-mode-hook")"#),
            "()"
        );
        assert_eq!(v(&engine, r#"(hook-names)"#), "()");
    }

    #[test]
    fn describe_variable_renders_hook_keys_not_bare_mode_names() {
        let engine = engine();
        load_with_deps(&engine, "help");
        // A hook KEY renders its registered functions.
        engine.set_snapshot(EditorSnapshot {
            hooks: vec![("rust-mode-hook".into(), vec!["my-setup".into()])],
            ..Default::default()
        });
        assert_eq!(
            v(
                &engine,
                r#"(if (member "rust-mode-hook" (variable-list)) "y" "n")"#
            ),
            "\"y\"",
            "hook key missing from the C-h v picker"
        );
        let out = engine
            .eval(r#"(describe-variable-show "rust-mode-hook")"#)
            .unwrap();
        let rendered = out.commands.iter().find_map(|c| match c {
            EditorCommand::RenderBuffer { text, .. } => Some(text.clone()),
            _ => None,
        });
        let text = rendered.expect("describe-variable-show must render a buffer");
        assert!(text.contains("Registered functions"), "got: {text}");
        assert!(text.contains("my-setup"), "got: {text}");
        // Hooks are separate from the mode itself: a <mode>-hook names the
        // mode command to view instead.
        assert!(
            text.contains("describe-function (rust-mode)"),
            "hook help must point at the mode: {text}"
        );
        // A non-mode hook (no -mode-hook suffix) has no mode to point at.
        engine.set_snapshot(EditorSnapshot {
            hooks: vec![("kill-buffer-hook".into(), vec!["save-stuff".into()])],
            ..Default::default()
        });
        let out = engine
            .eval(r#"(describe-variable-show "kill-buffer-hook")"#)
            .unwrap();
        let rendered = out.commands.iter().find_map(|c| match c {
            EditorCommand::RenderBuffer { text, .. } => Some(text.clone()),
            _ => None,
        });
        let text = rendered.expect("describe-variable-show must render a buffer");
        assert!(
            !text.contains("belongs to"),
            "non-mode hook must not name a mode: {text}"
        );
        // A BARE mode name is a command, not a variable: it is NOT offered by
        // the picker and does NOT grab the mode's hook.
        assert_eq!(
            v(
                &engine,
                r#"(if (member "rust-mode" (variable-list)) "y" "n")"#
            ),
            "\"n\"",
            "bare mode name must not be offered as a variable"
        );
        let out = engine
            .eval(r#"(describe-variable-show "rust-mode")"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .all(|c| !matches!(c, EditorCommand::RenderBuffer { text, .. }
                     if text.contains("Registered functions"))),
            "bare mode name must not render the hook: {:?}",
            out.commands
        );
    }

    #[test]
    fn minor_mode_registry_roundtrip() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        engine
            .eval(
                r#"(minor-mode--register! 'test-mode
                                        (list (cons 'lighter " Tst")
                                              (cons 'init-value #f)
                                              (cons 'keymap '())))"#,
            )
            .unwrap();
        assert_eq!(v(&engine, "(minor-mode--registered? 'test-mode)"), "#t");
        assert_eq!(v(&engine, "(minor-mode--registered? 'nope)"), "#f");
        assert_eq!(v(&engine, "(minor-mode-lighter 'test-mode)"), "\" Tst\"");
        assert_eq!(v(&engine, "(minor-mode-init-value 'test-mode)"), "#f");
    }

    #[test]
    fn minor_mode_state_lives_on_the_mode_stack() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        engine
            .eval(r#"(minor-mode--register! 'm1 (list (cons 'lighter "") (cons 'init-value #f) (cons 'keymap '())))"#)
            .unwrap();
        // Off while the snapshot's stack carries no minor modes.
        assert_eq!(v(&engine, "(minor-mode--on? 'm1)"), "#f");
        // On: the mode is a stack entry, published as the snapshot's
        // space-joined minor_modes.
        engine.set_snapshot(EditorSnapshot {
            minor_modes: "m1".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(minor-mode--on? 'm1)"), "#t");
        // Enable/disable queue the Rust stack commands; the toggle itself is
        // idempotent at the Scheme layer (no command when already off).
        let on = engine.eval(r#"(enable-minor-mode "m1")"#).unwrap();
        assert!(
            on.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "m1"))
        );
        let off = engine
            .eval(r#"(disable-minor-mode "m1") (disable-minor-mode "m1")"#)
            .unwrap();
        // Scheme queues on every call — the editor's apply arm is the
        // idempotency point (it no-ops when the mode isn't on the stack).
        assert!(
            off.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::DisableMinorMode(n) if n == "m1"))
        );
    }

    #[test]
    fn define_minor_mode_expands_and_toggles() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        let defined = engine
            .eval(
                r#"(define-minor-mode test-mode
                     "A test minor mode."
                     :lighter " Tst"
                     :keymap (("ctrl-c t" test-mode-thing))
                     (message "test-mode body ran"))"#,
            )
            .unwrap();
        // The command exists and is M-x registered.
        assert_eq!(
            v(
                &engine,
                r#"(if (member "test-mode" *interactive-commands*) "y" "n")"#
            ),
            "\"y\""
        );
        // Registered with the right lighter and keymap.
        assert_eq!(v(&engine, "(minor-mode-lighter 'test-mode)"), "\" Tst\"");
        assert_eq!(
            v(&engine, "(length (minor-mode--prop 'test-mode 'keymap))"),
            "1"
        );
        // Registered on the Rust side: stack entry + lighter + init-value.
        assert!(
            defined.commands.iter().any(
                |c| matches!(c, EditorCommand::RegisterMinorMode { name, lighter, init_value, global }
                    if name == "test-mode" && lighter == " Tst" && !init_value && !global)
            ),
            "no RegisterMinorMode queued: {:?}",
            defined.commands
        );
        // Toggle on: EnableMinorMode queued, body thunk runs. The state itself
        // lives in Rust — no RunHook and no SetModeLineSlot from Scheme (the
        // editor fires the hook on apply; the lighter renders from the stack).
        let out = engine.eval("(test-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "test-mode"))
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(_))),
            "expected body message, got {:?}",
            out.commands
        );
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(_))),
            "Scheme must not fire hooks: {:?}",
            out.commands
        );
        // Toggle off: the snapshot now carries the mode as active, so the
        // toggle flips to DisableMinorMode.
        engine.set_snapshot(EditorSnapshot {
            minor_modes: "test-mode".into(),
            ..Default::default()
        });
        let out = engine.eval("(test-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::DisableMinorMode(n) if n == "test-mode"))
        );
        // Explicit arg semantics against a live snapshot: #f disables, 1 is a
        // no-op when already on, 0 disables.
        engine.eval("(test-mode #f)").unwrap();
        let out = engine.eval("(test-mode 1)").unwrap();
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(_))),
            "no redundant enable while on: {:?}",
            out.commands
        );
        engine.eval("(test-mode 0)").unwrap();
        engine.set_snapshot(EditorSnapshot::default());
        let out = engine.eval("(test-mode 1)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "test-mode"))
        );
        // Synthesized Emacs-parity bindings exist (with-syntax symbol splice
        // worked). No `bound?` primitive — evaluate the names directly; an
        // unbound identifier would error through `.unwrap()`.
        assert!(
            v(&engine, "test-mode-map").contains("ctrl-c t"),
            "test-mode-map missing bindings: {:?}",
            v(&engine, "test-mode-map")
        );
        // The inert NAME-hook decoy is gone — evaluating it errors as unbound.
        assert!(
            engine.eval("test-mode-hook").is_err(),
            "NAME-hook decoy is back"
        );
        // No mode-line slot is registered at define time — the lighter renders
        // from the stack entry RegisterMinorMode just created.
        assert!(
            !defined
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetModeLineFormat(_))),
            "no scheme-side mode line registration expected: {:?}",
            defined.commands
        );
    }

    #[test]
    fn minor_mode_reads_see_toggles_queued_in_the_same_script() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        engine
            .eval(
                r#"(define *flips* 0)
                   (define-minor-mode twice-mode "T." (set! *flips* (+ *flips* 1)))"#,
            )
            .unwrap();
        // Two toggles in one script: on, then off — the body runs on each
        // flip, and the last queued state wins.
        let out = engine
            .eval("(list (twice-mode) (twice-mode) (minor-mode-enabled? 'twice-mode))")
            .unwrap();
        assert_eq!(out.value.as_deref(), Some("(#t #f #f)"));
        assert_eq!(v(&engine, "*flips*"), "2");
        let toggles: Vec<_> = out
            .commands
            .iter()
            .filter_map(|c| match c {
                EditorCommand::EnableMinorMode(n) => Some(format!("+{n}")),
                EditorCommand::DisableMinorMode(n) => Some(format!("-{n}")),
                _ => None,
            })
            .collect();
        assert_eq!(toggles, ["+twice-mode", "-twice-mode"]);
        // An explicit enable is visible to a read later in the same script,
        // as is a direct primitive call.
        assert_eq!(
            v(&engine, "(twice-mode 1) (minor-mode-enabled? 'twice-mode)"),
            "#t"
        );
        assert_eq!(
            v(
                &engine,
                r#"(enable-minor-mode "other") (disable-minor-mode "absent") (active-minor-modes)"#
            ),
            "\"other\""
        );
        // A fresh script starts from the snapshot alone: the previous jobs'
        // toggles were never applied here, so the stack (empty) is the truth.
        assert_eq!(v(&engine, "(minor-mode-enabled? 'twice-mode)"), "#f");
        engine.set_snapshot(EditorSnapshot {
            minor_modes: "twice-mode".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(minor-mode-enabled? 'twice-mode)"), "#t");
        assert_eq!(
            v(&engine, "(twice-mode 0) (minor-mode-enabled? 'twice-mode)"),
            "#f"
        );
        // After a buffer switch, toggles target the new buffer, so the
        // (old buffer's) reads don't pick them up.
        engine.set_snapshot(EditorSnapshot::default());
        assert_eq!(
            v(
                &engine,
                r#"(switch-to-buffer "other") (twice-mode 1) (minor-mode-enabled? 'twice-mode)"#
            ),
            "#f"
        );
    }

    #[test]
    fn minor_mode_rejects_unknown_keywords_and_bad_docs() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        assert!(
            engine
                .eval(r#"(define-minor-mode bad-mode "d." :group 'tools)"#)
                .is_err()
        );
        assert!(engine.eval(r#"(define-minor-mode bad-mode 42)"#).is_err());
        assert!(
            engine
                .eval(r#"(define-minor-mode bad-mode "d." :lighter)"#)
                .is_err()
        );
    }

    #[test]
    fn minor_mode_rejects_keyword_after_body_starts() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        // A keyword following the first body form must still be parsed as a
        // keyword (not absorbed into the body) — an UNSUPPORTED one must
        // therefore error loudly instead of silently becoming body code.
        assert!(
            engine
                .eval(
                    r#"(define-minor-mode bad-mode "d."
                        (message "body one")
                        :group 'tools)"#
                )
                .is_err()
        );
        // And a supported keyword after the body still takes effect.
        engine
            .eval(
                r#"(define-minor-mode late-mode "d."
                        (message "body one")
                        :lighter " Lte")"#,
            )
            .unwrap();
        assert_eq!(v(&engine, "(minor-mode-lighter 'late-mode)"), "\" Lte\"");
    }

    #[test]
    fn minor_mode_keymap_binds_are_mode_scoped_not_global() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        engine
            .eval(
                r#"(define (gated-thing) (message "thing ran"))
                   (define-minor-mode gate-mode
                     "Scoped."
                     :keymap (("ctrl-c g" gated-thing)))"#,
            )
            .unwrap();
        // The chord lands in the mode's OWN map plus the per-state maps for
        // evil/helix — all scoped to the mode — and NOT in the shared global
        // Normal maps (two modes can bind the same chord; Emacs-style users
        // get the bindings too).
        assert_eq!(
            v(&engine, r#"(key-binding "gate-mode" "ctrl-c g")"#),
            "\"gated-thing\""
        );
        assert_eq!(
            v(
                &engine,
                r#"(key-binding "evil-normal:gate-mode" "ctrl-c g")"#
            ),
            "\"gated-thing\""
        );
        assert_eq!(
            v(
                &engine,
                r#"(key-binding "helix-normal:gate-mode" "ctrl-c g")"#
            ),
            "\"gated-thing\""
        );
        assert_eq!(
            v(&engine, r#"(key-binding "evil-normal" "ctrl-c g")"#),
            "\"\""
        );
        assert_eq!(
            v(&engine, r#"(key-binding "helix-normal" "ctrl-c g")"#),
            "\"\""
        );
    }

    #[test]
    fn minor_mode_public_api_and_startup() {
        // Full startup order proves the new module loads clean with deps.
        let engine = engine();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine
            .eval(r#"(define-minor-mode smoke-mode "d." :lighter " Sm")"#)
            .unwrap();
        assert_eq!(v(&engine, "(minor-mode-enabled? 'smoke-mode)"), "#f");
        // Toggling queues the Rust stack command; the reported state follows
        // the snapshot's minor_modes (the editor's stack).
        let out = engine.eval("(smoke-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "smoke-mode"))
        );
        engine.set_snapshot(EditorSnapshot {
            minor_modes: "smoke-mode".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(minor-mode-enabled? 'smoke-mode)"), "#t");
    }

    #[test]
    fn define_minor_mode_lists_in_describe_mode() {
        // Full startup: help-extras (register-minor-mode / enabled-minor-modes)
        // must be loaded, as the define-minor-mode expansion now calls it.
        let engine = engine();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine
            .eval(r#"(define-minor-mode dm-mode "Doc mode." :lighter " DM")"#)
            .unwrap();
        // Off by default: not listed.
        assert_eq!(
            v(
                &engine,
                r#"(if (member "dm-mode" (enabled-minor-modes)) "y" "n")"#
            ),
            "\"n\""
        );
        engine.eval("(dm-mode 1)").unwrap();
        engine.set_snapshot(EditorSnapshot {
            minor_modes: "dm-mode".into(),
            ..Default::default()
        });
        assert_eq!(
            v(
                &engine,
                r#"(if (member "dm-mode" (enabled-minor-modes)) "y" "n")"#
            ),
            "\"y\""
        );
        // Toggling off queues the removal from the stack; with the stack
        // applied (snapshot reset), it's gone from the report.
        engine.eval("(dm-mode 0)").unwrap();
        engine.set_snapshot(EditorSnapshot::default());
        assert_eq!(
            v(
                &engine,
                r#"(if (member "dm-mode" (enabled-minor-modes)) "y" "n")"#
            ),
            "\"n\""
        );
    }
}

mod derived_mode_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        engine
    }

    fn v(engine: &ScriptEngine, expr: &str) -> String {
        engine.eval(expr).unwrap().value.unwrap()
    }

    #[test]
    fn define_derived_mode_bare_naming_and_registry() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        load_with_deps(&engine, "derived-mode");
        engine.eval("(define *mylang-ran* #f)").unwrap();
        // Both spellings name the mode "mylang"; the command is mylang-mode.
        let out = engine
            .eval(
                r#"(define-derived-mode mylang-mode fundamental "M."
                     :keymap (("ctrl-c z" mylang-cmd))
                     (set! *mylang-ran* #t))"#,
            )
            .unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RegisterMode { name, parent, language }
                    if name == "mylang" && parent.is_empty() && language.is_empty()
            )),
            "expected RegisterMode(mylang, no parent, no language): {:?}",
            out.commands
        );
        // Keys are scoped to the BARE name (stack entries are bare).
        assert!(out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::DefineKey(m, s, _)
                if (m == "mylang" || m == "evil-normal:mylang" || m == "helix-normal:mylang")
                    && s == "ctrl-c z"
        )));
        // Running the command: the setup body runs, then the switch to the
        // BARE mode name.
        let out = engine.eval("(mylang-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetMajorMode(m) if m == "mylang"))
        );
        assert_eq!(v(&engine, "(if *mylang-ran* \"y\" \"n\")"), "\"y\"");
        // No RunHook is queued by the macro anymore — the editor fires the
        // whole chain bottom-up on the SetMajorMode apply.
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(_)))
        );
        // M-x registration and the synthesized parity bindings use the
        // COMMAND name.
        assert_eq!(
            v(
                &engine,
                r#"(if (member "mylang-mode" *interactive-commands*) "y" "n")"#
            ),
            "\"y\""
        );
        assert!(v(&engine, "mylang-mode-map").contains("ctrl-c z"));
        // The inert NAME-hook decoy is gone — evaluating it errors as unbound.
        assert!(
            engine.eval("mylang-mode-hook").is_err(),
            "NAME-hook decoy is back"
        );
        // The bare spelling of CHILD works identically.
        engine
            .eval(r#"(define-derived-mode other fundamental "O.")"#)
            .unwrap();
        let out = engine.eval("(other-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetMajorMode(m) if m == "other"))
        );
        // Unsupported keywords still error at expansion — before and after
        // the first body form.
        assert!(
            engine
                .eval(r#"(define-derived-mode bad-mode fundamental "d." :group 'x)"#)
                .is_err()
        );
        assert!(
            engine
                .eval(
                    r#"(define-derived-mode bad-mode fundamental "d."
                     (message "body one")
                     :group 'x)"#
                )
                .is_err()
        );
    }

    #[test]
    fn derived_mode_setups_chain_ancestors_first() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        load_with_deps(&engine, "derived-mode");
        engine.eval("(define *trace* '())").unwrap();
        engine
            .eval(
                r#"(define-derived-mode ga-mode fundamental "A."
                     (set! *trace* (cons "ga" *trace*)))
                   (define-derived-mode gb-mode ga "B."
                     (set! *trace* (cons "gb" *trace*)))"#,
            )
            .unwrap();
        engine.eval("(gb-mode)").unwrap();
        // cons order: "gb" is first in the list, so "ga" ran BEFORE it.
        assert_eq!(
            v(&engine, r#"(if (equal? *trace* '("gb" "ga")) "y" "n")"#),
            "\"y\""
        );
    }

    #[test]
    fn derived_mode_refuses_existing_command_but_reloads_own() {
        let engine = engine();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        // rust-mode is a bundled, registered command → refuse.
        assert!(
            engine
                .eval(r#"(define-derived-mode rust-mode fundamental "R.")"#)
                .is_err()
        );
        // Re-defining a framework-made mode (a config reload) is fine.
        engine
            .eval(r#"(define-derived-mode mine-mode fundamental "M.")"#)
            .unwrap();
        assert!(
            engine
                .eval(r#"(define-derived-mode mine-mode fundamental "M.")"#)
                .is_ok()
        );
    }

    #[test]
    fn derived_mode_language_keyword() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        load_with_deps(&engine, "derived-mode");
        let out = engine
            .eval(r#"(define-derived-mode mylang fundamental "M." :language mylang)"#)
            .unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RegisterMode { name, language, .. }
                    if name == "mylang" && language == "mylang"
            )),
            "expected RegisterMode with language: {:?}",
            out.commands
        );
        // A non-symbol/string :language value is refused at expansion.
        assert!(
            engine
                .eval(r#"(define-derived-mode bad fundamental "B." :language 42)"#)
                .is_err()
        );
    }

    #[test]
    fn derived_mode_keymap_is_mode_scoped() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        load_with_deps(&engine, "derived-mode");
        let out = engine
            .eval(
                r#"(define-derived-mode zz-mode fundamental "Z."
                     :keymap (("ctrl-c z" zz-cmd)))"#,
            )
            .unwrap();
        // The :keymap must land in the mode's own map and the per-state maps
        // (bare mode name), NOT the shared global Normal maps — a derived
        // mode's keys work in that mode only.
        let mut scoped = 0;
        let mut global = 0;
        for c in &out.commands {
            if let EditorCommand::DefineKey(map, seq, _) = c
                && seq == "ctrl-c z"
            {
                match map.as_str() {
                    "zz" | "evil-normal:zz" | "helix-normal:zz" => scoped += 1,
                    "evil-normal" | "helix-normal" => global += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(
            scoped, 3,
            "expected 3 mode-scoped DefineKey: {:?}",
            out.commands
        );
        assert_eq!(
            global, 0,
            "derived keys must not land in the global Normal maps"
        );
    }

    #[test]
    fn fundamental_parent_hook_is_not_fired_by_the_macro() {
        let engine = engine();
        load_with_deps(&engine, "minor-mode");
        load_with_deps(&engine, "derived-mode");
        engine
            .eval(r#"(define-derived-mode fz-mode fundamental "F.")"#)
            .unwrap();
        let out = engine.eval("(fz-mode)").unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetMajorMode(m) if m == "fz"))
        );
        // `fundamental` is always at the bottom of the stack, so the editor's
        // run_mode_hooks_once fires it once on the SetMajorMode apply — the
        // macro never fires mode hooks itself.
        assert!(
            !out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::RunHook(h) if h == "fundamental-hook")),
            "macro must not fire fundamental-hook: {:?}",
            out.commands
        );
    }

    #[test]
    fn register_mode_primitive_queues_the_definition() {
        let engine = engine();
        load_with_deps(&engine, "derived-mode");
        let out = engine
            .eval(r#"(register-mode "mylang" "mylang-parent" "")"#)
            .unwrap();
        assert!(
            out.commands.iter().any(|c| matches!(
                c,
                EditorCommand::RegisterMode {
                    name,
                    parent,
                    language,
                } if name == "mylang" && parent == "mylang-parent" && language.is_empty()
            )),
            "expected RegisterMode queued: {:?}",
            out.commands
        );
    }
}

mod auto_mode_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        engine
    }

    fn v(engine: &ScriptEngine, expr: &str) -> String {
        engine.eval(expr).unwrap().value.unwrap()
    }

    #[test]
    fn regex_valid_distinguishes_bad_pattern() {
        let engine = engine();
        assert_eq!(v(&engine, r#"(regex-valid? "\\.el$")"#), "#t");
        // NOTE: Emacs `\'` compiles here (redundant punctuation escapes are
        // allowed) — the dialect gotcha is match semantics, not compile. Use a
        // genuinely invalid pattern: unclosed bracket class.
        assert_eq!(v(&engine, r#"(regex-valid? "[a-")"#), "#f");
    }

    #[test]
    fn auto_mode_alist_walks_first_match_wins_and_dedups() {
        let engine = engine();
        load_with_deps(&engine, "derived-mode");
        engine
            .eval(
                r#"(add-auto-mode "\\.foo$" "foo-child")
                     (add-auto-mode "\\.foo$" "other-mode")"#,
            )
            .unwrap();
        // The LATER call wins for the same pattern (Emacs add-to-list
        // priority) — and the same-pattern entry is REPLACED, not duplicated,
        // so a reloaded config doesn't pile up duplicates.
        assert_eq!(
            v(&engine, r#"(auto-mode--match "/tmp/x/a.foo")"#),
            "\"other-mode\""
        );
        assert_eq!(v(&engine, "(length *auto-mode-alist*)"), "1");
        // No match → #f.
        assert_eq!(v(&engine, r#"(auto-mode--match "/tmp/x/a.bar")"#), "#f");
        // The live path is Rust: each add-auto-mode queues an AddAutoMode.
        // The table stores the COMMAND name verbatim — open_file dispatches to
        // it via eval-string, so derived-mode bodies and bundled wiring run.
        engine
            .eval(r#"(define-derived-mode kid-mode fundamental "K.")"#)
            .unwrap();
        let out = engine
            .eval(
                r#"(add-auto-mode "\\.kid$" "kid-mode")
                       (add-auto-mode "\\.special$" "magit-status")"#,
            )
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::AddAutoMode { pattern, mode }
                if pattern == "\\.kid$" && mode == "kid-mode"))
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::AddAutoMode { pattern, mode }
                if pattern == "\\.special$" && mode == "magit-status"))
        );
    }

    #[test]
    fn add_auto_mode_rejects_bad_pattern_loudly() {
        let engine = engine();
        load_with_deps(&engine, "derived-mode");
        // ONE eval containing a bad pattern AND a later good entry — a real
        // init.scm loads all its entries in a single eval, so "the rest of the
        // file still lands" must hold within THAT eval, not across separate
        // eval calls.
        let (commands, err) = engine.eval_collecting(
            r#"(add-auto-mode "[a-" "foo-mode")
               (add-auto-mode "\\.el$" "emacs-lisp-mode")"#,
        );
        // The bad pattern warns loudly (echo message naming the pattern) and
        // the eval does NOT error — a runtime error would drop every form
        // after the bad one, bricking the rest of init.
        assert!(
            err.is_none(),
            "bad pattern must not abort the eval: {err:?}"
        );
        let warned = commands.iter().find_map(|c| match c {
            EditorCommand::Message(text) => Some(text.clone()),
            _ => None,
        });
        let warned = warned.expect("bad pattern must warn");
        assert!(warned.contains("entry disabled"), "got: {warned}");
        assert!(
            warned.contains("[a-"),
            "message must name the pattern: {warned}"
        );
        // The bad entry must NOT be registered (either table).
        assert_eq!(
            v(&engine, r#"(member "[a-" (map car *auto-mode-alist*))"#),
            "#f"
        );
        // The LATER entry from the SAME eval still landed.
        assert_eq!(
            v(&engine, r#"(auto-mode--match "x.el")"#),
            "\"emacs-lisp-mode\""
        );
    }

    #[test]
    fn auto_mode_hook_switches_mode_for_matching_path() {
        let engine = engine();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine
            .eval(
                // add-auto-mode names the COMMAND (`<bare>-mode`), which
                // eval-string dispatches.
                r#"(define-derived-mode foo-child fundamental "Child.")
                     (add-auto-mode "\\.foo$" "foo-child-mode")"#,
            )
            .unwrap();
        // Simulate a file buffer by driving the hook's dispatch helper with an
        // explicit path (buffer-file-name can't be forced headlessly). The
        // mode command runs via eval-string, so its SetMajorMode lands in the
        // same command stream.
        let out = engine
            .eval(r#"(auto-mode--apply-for "/tmp/proj/readme.foo")"#)
            .unwrap();
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetMajorMode(m) if m == "foo-child")),
            "expected SetMajorMode(foo-child), got {:?}",
            out.commands
        );
    }

    #[test]
    fn add_auto_mode_rejects_bad_patterns_and_names() {
        let engine = engine();
        load_with_deps(&engine, "derived-mode");
        // Invalid regexes are swallowed engine-wide (string-match returns -1),
        // so only shape errors are checkable here.
        // A mode name that would execute as code instead of naming a command.
        assert!(
            engine
                .eval(r#"(add-auto-mode "\\.x$" "(bad) mode")"#)
                .is_err()
        );
        assert!(engine.eval(r#"(add-auto-mode "\\.x$" 42)"#).is_err());
        // A valid identifier still registers.
        engine
            .eval(r#"(add-auto-mode "\\.x$" "x-mode_2")"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(auto-mode--match "/a/b.c.x")"#),
            "\"x-mode_2\""
        );
    }
}

mod mode_local_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        engine
    }

    fn v(engine: &ScriptEngine, expr: &str) -> String {
        engine.eval(expr).unwrap().value.unwrap()
    }

    #[test]
    fn mode_local_set_get_isolates_modes() {
        let engine = engine();
        load_with_deps(&engine, "mode-local");
        engine
            .eval(
                r#"(mode-local-set "a-mode" 'tab-width 4)
                   (mode-local-set "b-mode" 'tab-width 8)
                   ;; Overwrite wins; explicit #f is a real value.
                   (mode-local-set "a-mode" 'tab-width 2)
                   (mode-local-set "a-mode" 'disabled #f)"#,
            )
            .unwrap();
        assert_eq!(
            v(&engine, r#"(mode-local-value "a-mode" 'tab-width 99)"#),
            "2"
        );
        assert_eq!(
            v(&engine, r#"(mode-local-value "b-mode" 'tab-width 99)"#),
            "8"
        );
        // Unknown mode / variable fall to the default.
        assert_eq!(
            v(&engine, r#"(mode-local-value "nope" 'tab-width 99)"#),
            "99"
        );
        assert_eq!(v(&engine, r#"(mode-local-value "a-mode" 'other 99)"#), "99");
        // Explicitly-set #f is a hit, not "unset" (values are stored wrapped).
        assert_eq!(
            v(&engine, r#"(mode-local-value "a-mode" 'disabled 'unset)"#),
            "#f"
        );
        // Symbol mode names normalize to the same slot.
        assert_eq!(
            v(&engine, r#"(mode-local-value 'a-mode 'tab-width 99)"#),
            "2"
        );
    }

    #[test]
    fn mode_local_value_stack_form_walks_top_down() {
        let engine = engine();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine
            .eval(
                r#"(setq-mode-local 'fundamental (indent 2))
                   (setq-mode-local 'mylang (indent 4))
                   (setq-mode-local 'my-minor (indent 8))"#,
            )
            .unwrap();
        // Stack: fundamental → mylang → my-minor (minor on top wins).
        engine.set_snapshot(EditorSnapshot {
            mode_stack: "fundamental mylang my-minor".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(mode-local-value 'indent 99)"), "8");
        // Drop the minor: the major wins.
        engine.set_snapshot(EditorSnapshot {
            mode_stack: "fundamental mylang".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(mode-local-value 'indent 99)"), "4");
        // Nothing set on the stack: default (fundamental has no 'tab-stop).
        engine.set_snapshot(EditorSnapshot {
            mode_stack: "fundamental other".into(),
            ..Default::default()
        });
        assert_eq!(v(&engine, "(mode-local-value 'tab-stop 99)"), "99");
        assert_eq!(v(&engine, "(mode-local-value 'indent 99)"), "2");
        // The explicit 3-arg form walks the registry's parent chain.
        engine.eval(r#"(register-mode "mylang" "" "")"#).unwrap();
        assert_eq!(v(&engine, "(mode-local-value 'mylang 'indent 99)"), "4");
        assert_eq!(v(&engine, "(mode-local-value 'mylang 'tab-stop 99)"), "99");
    }

    #[test]
    fn setq_mode_local_macro_bindings() {
        let engine = engine();
        load_with_deps(&engine, "mode-local");
        engine
            .eval(
                r#"(setq-mode-local "m-mode"
                       (indent 2)
                       (greeting (string-append "hi" "!")))"#,
            )
            .unwrap();
        assert_eq!(v(&engine, r#"(mode-local-value "m-mode" 'indent 0)"#), "2");
        assert_eq!(
            v(&engine, r#"(mode-local-value "m-mode" 'greeting "")"#),
            r#""hi!""#
        );
        // Zero bindings is a no-op, not an error.
        engine.eval(r#"(setq-mode-local "m-mode")"#).unwrap();
        // Malformed bindings error at expansion.
        assert!(
            engine
                .eval(r#"(setq-mode-local "m-mode" (lonely))"#)
                .is_err()
        );
    }

    #[test]
    fn derived_child_inherits_parent_mode_locals() {
        let engine = engine();
        load_with_deps(&engine, "derived-mode");
        engine
            .eval(
                r#"(define-derived-mode ml-parent fundamental "Parent.")
                   (define-derived-mode ml-child ml-parent "Child.")
                   (setq-mode-local "ml-parent" (inherited 7))
                   (setq-mode-local "ml-child" (own 3))"#,
            )
            .unwrap();
        // Parent value visible from the child; own value wins.
        assert_eq!(
            v(&engine, r#"(mode-local-value "ml-child" 'inherited 0)"#),
            "7"
        );
        assert_eq!(v(&engine, r#"(mode-local-value "ml-child" 'own 0)"#), "3");
        // The parent does NOT see the child's value.
        assert_eq!(v(&engine, r#"(mode-local-value "ml-parent" 'own 0)"#), "0");
        // The child override shadows the parent for shared vars.
        engine
            .eval(
                r#"(setq-mode-local "ml-parent" (shared 1))
                     (setq-mode-local "ml-child" (shared 2))"#,
            )
            .unwrap();
        assert_eq!(
            v(&engine, r#"(mode-local-value "ml-child" 'shared 0)"#),
            "2"
        );
        assert_eq!(
            v(&engine, r#"(mode-local-value "ml-parent" 'shared 0)"#),
            "1"
        );
        // The registry knows the edge — for the child AND for ml-parent
        // itself (a root mode sits on fundamental).
        assert_eq!(
            v(&engine, r#"(mode-local-parent "ml-child")"#),
            r#""ml-parent""#
        );
        assert_eq!(
            v(&engine, r#"(mode-local-parent "ml-parent")"#),
            r#""fundamental""#
        );
        // fundamental is shared space: a value set there is visible to every
        // mode that has not set its own (documented behavior).
        engine
            .eval(r#"(setq-mode-local "fundamental" (from-root 5))"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(mode-local-value "ml-child" 'from-root 0)"#),
            "5"
        );
        engine
            .eval(r#"(setq-mode-local "ml-child" (from-root 6))"#)
            .unwrap();
        assert_eq!(
            v(&engine, r#"(mode-local-value "ml-child" 'from-root 0)"#),
            "6"
        );
    }

    /// The explicit form inherits through a 3-level derived chain using only
    /// the mode registry — the Scheme-side parent table is gone.
    #[test]
    fn explicit_mode_local_inherits_through_three_level_chain() {
        let engine = engine();
        load_with_deps(&engine, "derived-mode");
        engine
            .eval(
                r#"(define-derived-mode ml3-a fundamental "A.")
                   (define-derived-mode ml3-b ml3-a "B.")
                   (define-derived-mode ml3-c ml3-b "C.")
                   (setq-mode-local "fundamental" (root 1))
                   (setq-mode-local "ml3-a" (from-a 2) (shadowed 10))
                   (setq-mode-local "ml3-b" (from-b 3) (shadowed 20))"#,
            )
            .unwrap();
        assert_eq!(v(&engine, r#"(mode-parent "ml3-c")"#), r#""ml3-b""#);
        assert_eq!(v(&engine, r#"(mode-parent "ml3-b")"#), r#""ml3-a""#);
        assert_eq!(v(&engine, r#"(mode-parent "ml3-a")"#), r#""fundamental""#);
        // Two levels up, one level up, and the nearest override wins.
        assert_eq!(v(&engine, r#"(mode-local-value "ml3-c" 'from-a 0)"#), "2");
        assert_eq!(v(&engine, r#"(mode-local-value "ml3-c" 'from-b 0)"#), "3");
        assert_eq!(
            v(&engine, r#"(mode-local-value "ml3-c" 'shadowed 0)"#),
            "20"
        );
        // Past the chain's root to fundamental, then the default.
        assert_eq!(v(&engine, r#"(mode-local-value 'ml3-c 'root 0)"#), "1");
        assert_eq!(v(&engine, r#"(mode-local-value "ml3-c" 'missing 0)"#), "0");
    }

    #[test]
    fn mode_local_chain_cycle_guard_returns_default() {
        let engine = engine();
        load_with_deps(&engine, "mode-local");
        // Runtime-CONSTRUCTED names: an eq?-based visited check would miss
        // these non-interned strings and recurse forever.
        engine
            .eval(
                r#"(register-mode (string-append "cyc" "-x")
                                  (string-append "cyc" "-y") "")
                   (register-mode (string-append "cyc" "-y")
                                  (string-append "cyc" "-x") "")"#,
            )
            .unwrap();
        // A hand-made cycle terminates at the default instead of looping.
        assert_eq!(v(&engine, r#"(mode-local-value "cyc-x" 'v 42)"#), "42");
        // Unregistered modes have no parent; fundamental is the root.
        assert_eq!(v(&engine, r#"(mode-parent "never-registered")"#), "#f");
        assert_eq!(v(&engine, r#"(mode-parent "fundamental")"#), "#f");
        // A bad mode-name type errors clearly instead of failing inside
        // string=?.
        assert!(engine.eval(r#"(mode-local-value 42 'v 0)"#).is_err());
    }
}

mod abbrev_hook_injection {
    use super::*;

    #[test]
    fn symbol_hook_receives_hostile_expansion_as_data() {
        let (engine, _rx) = ScriptEngine::new();
        crate::runtime::startup_scripts().iter().for_each(|src| {
            engine.eval(src).expect("startup script");
        });
        // A hook named by 'symbol receives the expansion via a string-built
        // eval-string; a quote in the expansion must stay DATA, not code.
        engine
            .eval(
                r#"(define hook-got #f)
                 (define (abbrev-test-hook s) (set! hook-got s))"#,
            )
            .unwrap();
        engine
        .eval(r#"(define-abbrev 'global-abbrev-table "z" "\") (evil-delete-buffer) (\"" abbrev-test-hook)"#)
        .unwrap();
        assert_eq!(
        engine
            .eval(r#"(begin (abbrev--call-pred 'abbrev-test-hook (cdr (assoc 'expansion (abbrev-symbol "z" 'global-abbrev-table)))) hook-got)"#)
            .unwrap()
            .value
            .unwrap(),
        r#""\") (evil-delete-buffer) (\"""#
    );
    }

    /// Rectangles (scheme/rectangles.scm): the region's corners become a
    /// display-column rectangle, and each command emits its row edits
    /// bottom-up from the one snapshot.
    #[test]
    fn rectangle_commands_edit_rows_bottom_up() {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "rectangles");
        // Mark at (row 0, col 1), point at (row 2, col 3).
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str("abcdef\nghijkl\nmnopqr\n"),
            point: 17,
            region: Some((1, 17)),
            selections: vec![(1, 17)],
            ..Default::default()
        });
        assert_eq!(
            engine.eval("(rectangle-bounds)").unwrap().value.as_deref(),
            Some("(0 2 1 3)")
        );
        let cmds = engine.eval("(kill-rectangle)").unwrap().commands;
        let edits: Vec<(usize, usize, String)> = cmds
            .iter()
            .filter_map(|c| match c {
                EditorCommand::ReplaceRegion { start, end, text } => {
                    Some((*start, *end, text.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            edits,
            [
                (15, 17, String::new()),
                (8, 10, String::new()),
                (1, 3, String::new())
            ],
            "bottom row first: {cmds:?}"
        );
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(1))));
        assert_eq!(
            engine.eval("*killed-rectangle*").unwrap().value.as_deref(),
            Some(r#"("bc" "hi" "no")"#)
        );
        // A tab cut by the left edge comes back as spaces.
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str("\tab\n"),
            ..Default::default()
        });
        assert_eq!(
            engine
                .eval("(rectangle-row 0 2 5 4)")
                .unwrap()
                .value
                .as_deref(),
            Some(r#"(0 2 2 0 0 "  a")"#)
        );
        assert_eq!(
            engine
                .eval("(display-column 2 4)")
                .unwrap()
                .value
                .as_deref(),
            Some("5")
        );
    }

    /// Registers (scheme/registers.scm): text/number registers through the
    /// finishers the `read-char` prompt calls, and `C-u` read via
    /// `(current-prefix-arg)`.
    #[test]
    fn registers_store_text_numbers_and_points() {
        let (engine, _rx) = ScriptEngine::new();
        load_with_deps(&engine, "registers");
        engine.set_snapshot(EditorSnapshot {
            name: "notes".into(),
            text: Rope::from_str("hello world 42\n"),
            point: 0,
            region: Some((0, 5)),
            selections: vec![(5, 0)],
            prefix_arg: Some(4),
            ..Default::default()
        });
        let cmds = engine.eval("(copy-to-register)").unwrap().commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::ReadChar { .. })),
            "prompts for the register: {cmds:?}"
        );
        // With C-u, copying also deletes the region.
        let cmds = engine
            .eval(r#"(copy-to-register-finish "a")"#)
            .unwrap()
            .commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::DeleteRegion { start: 0, end: 5 })),
            "{cmds:?}"
        );
        assert_eq!(
            engine
                .eval(r#"(get-register "a")"#)
                .unwrap()
                .value
                .as_deref(),
            Some(r#"("text" . "hello")"#)
        );
        // number-to-register with no prefix reads the number at point.
        engine.set_snapshot(EditorSnapshot {
            name: "notes".into(),
            text: Rope::from_str("hello world 42\n"),
            point: 12,
            ..Default::default()
        });
        engine.eval("(number-to-register)").unwrap();
        let cmds = engine
            .eval(r#"(number-to-register-finish "n")"#)
            .unwrap()
            .commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::GotoChar(14)))
        );
        engine.eval("(increment-register)").unwrap();
        engine.eval(r#"(increment-register-finish "n")"#).unwrap();
        assert_eq!(
            engine
                .eval(r#"(get-register "n")"#)
                .unwrap()
                .value
                .as_deref(),
            Some(r#"("number" . 43)"#)
        );
        // A point register holds a buffer-bound marker.
        engine.eval(r#"(point-to-register-finish "p")"#).unwrap();
        assert_eq!(
            engine
                .eval(r#"(marker-position (list-ref (get-register "p") 3))"#)
                .unwrap()
                .value
                .as_deref(),
            Some("12")
        );
        assert_eq!(
            engine
                .eval(r#"(describe-register-contents "n" (get-register "n"))"#)
                .unwrap()
                .value
                .as_deref(),
            Some(r#""Register n contains the number 43""#)
        );
    }

    /// Buffer-bound markers park while their buffer isn't active and resume
    /// tracking edits when it is; plain markers are dropped on a switch.
    #[test]
    fn buffer_markers_survive_a_buffer_switch() {
        let (engine, _rx) = ScriptEngine::new();
        engine.set_snapshot(EditorSnapshot {
            name: "a".into(),
            text: Rope::from_str("0123456789"),
            ..Default::default()
        });
        engine.eval("(define bm (make-buffer-marker 4))").unwrap();
        engine.eval("(define pm (make-marker 4))").unwrap();
        let pos = |name: &str| {
            engine
                .eval(&format!("(marker-position {name})"))
                .unwrap()
                .value
                .unwrap()
        };
        engine.switch_markers("a", "b");
        // Edits in buffer b don't move a's marker; the plain one is gone.
        engine.adjust_markers(0, 0, 3);
        assert_eq!(pos("bm"), "4");
        assert_eq!(pos("pm"), "-1");
        engine.switch_markers("b", "a");
        engine.adjust_markers(0, 0, 2);
        assert_eq!(pos("bm"), "6");
    }

    #[test]
    fn read_only_guards_for_rectangles_registers_abbrevs_yasnippet_and_shell_command() {
        let (engine, _rx) = ScriptEngine::new();
        for m in [
            "rectangles",
            "registers",
            "abbrev",
            "yasnippet",
            "shell-command",
        ] {
            load_with_deps(&engine, m);
        }

        let assert_ro = |label: &str, cmds: &[EditorCommand]| {
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{label}: expected read-only message, got {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::Insert(_)
                        | EditorCommand::InsertAt { .. }
                        | EditorCommand::DeleteRegion { .. }
                        | EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::GotoChar(_)
                        | EditorCommand::SnippetExpand(_)
                        | EditorCommand::ReadString { .. }
                        | EditorCommand::ReadChar { .. }
                )),
                "{label}: must not edit, prompt, or move point on read-only: {cmds:?}"
            );
        };

        // 1. Rectangles on read-only buffer preserve *killed-rectangle* and emit no edits.
        engine.set_snapshot(EditorSnapshot {
            name: "ro.txt".into(),
            text: Rope::from_str("abcdef\n123456\n"),
            point: 11,
            region: Some((1, 11)),
            selections: vec![(1, 11)],
            read_only: true,
            ..Default::default()
        });
        engine
            .eval(r#"(set! *killed-rectangle* '("ORIG"))"#)
            .unwrap();
        for cmd in [
            "(kill-rectangle)",
            "(delete-rectangle)",
            "(open-rectangle)",
            "(clear-rectangle)",
            "(yank-rectangle)",
            "(string-rectangle)",
            "(rectangle-number-lines)",
        ] {
            assert_ro(cmd, &engine.eval(cmd).unwrap().commands);
        }
        assert_eq!(
            engine.eval("*killed-rectangle*").unwrap().value.as_deref(),
            Some(r#"("ORIG")"#)
        );

        // 2. Registers: insert-register (and C-u copy-to-register / copy-rectangle-to-register).
        engine
            .eval(r#"(set-register "a" (cons "text" "INJECTED"))"#)
            .unwrap();
        engine.eval("(set! *reg-arg* 4)").unwrap();
        engine.eval("(set! *reg-region* (list 0 4))").unwrap();
        engine.eval("(set! *reg-rect* (list 0 1 1 4))").unwrap();
        for cmd in [
            "(insert-register)",
            r#"(insert-register-finish "a")"#,
            r#"(copy-to-register-finish "b")"#,
            r#"(copy-rectangle-to-register-finish "c")"#,
        ] {
            assert_ro(cmd, &engine.eval(cmd).unwrap().commands);
        }

        // 3. Abbrev & YASnippet on read-only buffer.
        engine.set_snapshot(EditorSnapshot {
            name: "ro.txt".into(),
            text: Rope::from_str("fn"),
            point: 2,
            read_only: true,
            ..Default::default()
        });
        engine
            .eval(r#"(define-abbrev 'global-abbrev-table "fn" "function")"#)
            .unwrap();
        for cmd in ["(expand-abbrev)", "(abbrev-prefix-mark)", "(yas-expand)"] {
            assert_ro(cmd, &engine.eval(cmd).unwrap().commands);
        }
        assert_eq!(
            engine.eval("*abbrev-last*").unwrap().value.as_deref(),
            Some("#f")
        );

        // 4. Shell-command insert / replace on read-only refuses without running the command.
        let sentinel =
            std::env::temp_dir().join(format!("macros-ro-shell-sentinel-{}", std::process::id()));
        let _ = std::fs::remove_file(&sentinel);
        let sh_cmd = format!(
            r#"(shell-command-run "/tmp" "touch {} && echo HI" #t)"#,
            sentinel.display()
        );
        assert_ro("shell-command-run", &engine.eval(&sh_cmd).unwrap().commands);
        let sh_reg = format!(
            r#"(shell-command-on-region-run "/tmp" 0 2 "fn" "touch {} && echo HI" #t)"#,
            sentinel.display()
        );
        assert_ro(
            "shell-command-on-region-run",
            &engine.eval(&sh_reg).unwrap().commands,
        );
        assert!(
            !sentinel.exists(),
            "read-only shell command must not spawn external command"
        );
    }
}

mod minor_mode_stack_lib {
    use super::*;

    fn engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        engine
    }

    #[test]
    fn enable_disable_minor_mode_queue_commands() {
        let engine = engine();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        let out = engine
            .eval(
                r#"(register-minor-mode-def "m1" " M1" #f)
                   (enable-minor-mode "m1")
                   (disable-minor-mode "m1")"#,
            )
            .unwrap();
        assert!(out.commands.iter().any(|c| matches!(
            c,
            EditorCommand::RegisterMinorMode { name, lighter, init_value, global }
                if name == "m1" && lighter == " M1" && !init_value && !global
        )));
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "m1"))
        );
        assert!(
            out.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::DisableMinorMode(n) if n == "m1"))
        );
    }
}
