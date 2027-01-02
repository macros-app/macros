use ropey::Rope;

use super::helpers::load_with_deps;
use super::*;

#[test]
fn evil_bind_command_by_identity() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");

    // Bind by IDENTITY: a bare command procedure (a builtin here), not a
    // "name" string — so editor tooling sees a real reference.
    let bind_cmds = engine
        .eval(r#"(evil-define-key "normal" "rust" "space g l" lsp-find-references)"#)
        .expect("bind by identity")
        .commands;
    let bound_expr = bind_cmds
        .iter()
        .find_map(|c| match c {
            EditorCommand::DefineKey(_, _, command) => Some(command.clone()),
            _ => None,
        })
        .expect("DefineKey emitted");
    // The keypress evals the stored dispatcher, which calls the stored
    // procedure, which enqueues the real command.
    let cmds = engine.eval(&format!("({bound_expr})")).unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::Lsp(LspCmd::References))),
        "identity binding should dispatch LspReferences: {cmds:?}"
    );

    // Canonical config form: a 'name symbol binds directly (no table entry),
    // the same as the string path — resolution is deferred to keypress.
    let cmds = engine
        .eval(r#"(evil-define-key "normal" "zig" "space g l" 'lsp-find-references)"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::DefineKey(m, s, cmd)
                if m == "evil-normal:zig" && s == "space g l" && cmd == "lsp-find-references")),
        "symbol binding should define-key directly: {cmds:?}"
    );

    // Back-compat: a "name" string still binds directly (no table entry).
    let cmds = engine
        .eval(r#"(evil-define-key "normal" "go" "space g l" "lsp-find-references")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::DefineKey(m, s, cmd)
                if m == "evil-normal:go" && s == "space g l" && cmd == "lsp-find-references")),
        "name-string binding should define-key directly: {cmds:?}"
    );
}

#[test]
fn evil_ctrl_chords_bound_in_evil_keymap() {
    let (engine, _rx) = ScriptEngine::new();
    let cmds: Vec<_> = crate::runtime::script_with_deps("evil")
        .into_iter()
        .flat_map(|s| engine.eval(s).expect("evil dep").commands)
        .collect();
    let bound = |mode: &str, chord: &str, to: &str| {
        cmds.iter().any(|c| {
            matches!(c, EditorCommand::DefineKey(m, s, cmd)
            if m == mode && s == chord && cmd == to)
        })
    };
    // C-v must enter block-wise visual — otherwise it falls through to the
    // Emacs `ctrl-v` = scroll-up and the cursor jumps a page toward the bottom.
    assert!(
        bound("evil-normal", "ctrl-v", "evil-visual-block-state"),
        "C-v should enter block-wise visual in evil-normal"
    );
    // The half-page scroll chords stay bound in the evil keymap (the Rust
    // dispatch now consults it for Ctrl chords, so these actually fire).
    assert!(bound("evil-normal", "ctrl-d", "evil-scroll-down"));
    assert!(bound("evil-normal", "ctrl-u", "evil-scroll-up"));
}

#[test]
fn evil_edit_operators_and_motions_bound() {
    let (engine, _rx) = ScriptEngine::new();
    let cmds: Vec<_> = crate::runtime::script_with_deps("evil")
        .into_iter()
        .flat_map(|s| engine.eval(s).expect("evil dep").commands)
        .collect();
    let bound = |mode: &str, chord: &str, to: &str| {
        cmds.iter().any(|c| {
            matches!(c, EditorCommand::DefineKey(m, s, cmd)
            if m == mode && s == chord && cmd == to)
        })
    };
    // Single-key edits: `x` must delete INTO the register (not the plain
    // `delete-char`), and `r`/`s`/`S`/`~`/`J` must be bound.
    assert!(bound("evil-normal", "x", "evil-delete-char"));
    assert!(bound("evil-normal", "r", "evil-replace-char"));
    assert!(bound("evil-normal", "s", "evil-substitute-char"));
    assert!(bound("evil-normal", "shift-s", "evil-change-line"));
    assert!(bound("evil-normal", "~", "evil-toggle-case"));
    assert!(bound("evil-normal", "shift-j", "evil-join-line"));
    // Motions: end-of-word, first-non-blank, and the Vim-correct gg/G.
    assert!(bound("evil-normal", "e", "evil-forward-word-end"));
    assert!(bound("evil-normal", "^", "evil-first-non-blank"));
    assert!(bound("evil-normal", "g g", "evil-goto-first-line"));
    assert!(bound("evil-normal", "shift-g", "evil-goto-last-line"));
    // d / c / y are operators (the grammar resolves the motion), plus the
    // D / C shorthands.
    assert!(bound("evil-normal", "d", r#"evil-operator "delete""#));
    assert!(bound("evil-normal", "c", r#"evil-operator "change""#));
    assert!(bound("evil-normal", "y", r#"evil-operator "yank""#));
    assert!(bound("evil-normal", ">", r#"evil-operator "indent""#));
    assert!(bound("evil-operator", "w", r#"evil-motion "w""#));
    assert!(bound("evil-operator", "$", r#"evil-motion "$""#));
    assert!(bound("evil-operator", "g g", r#"evil-motion "gg""#));
    assert!(bound("evil-operator", "f", r#"evil-motion-find "f" %c"#));
    assert!(bound("evil-normal", "shift-d", "evil-delete-to-eol"));
    assert!(bound("evil-normal", "shift-c", "evil-change-to-eol"));
    // `.` repeats the last change; it takes a count (`3.`).
    assert!(bound("evil-normal", ".", "evil-repeat"));
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::SetCountAware(n) if n == "evil-repeat"))
    );
    // Visual additions: change/substitute, swap-ends, and case folding.
    assert!(bound("evil-visual", "c", "evil-visual-change"));
    assert!(bound("evil-visual", "s", "evil-visual-change"));
    assert!(bound("evil-visual", "o", "exchange-point-and-mark"));
    assert!(bound("evil-visual", "u", "evil-visual-downcase"));
    assert!(bound("evil-visual", "shift-u", "evil-visual-upcase"));
    assert!(bound("evil-visual", "e", "evil-forward-word-end"));
    assert!(bound("evil-visual-line", "c", "evil-visual-line-change"));
    assert!(bound("evil-visual-line", "u", "evil-visual-downcase"));
    assert!(bound("evil-visual-line", "shift-u", "evil-visual-upcase"));
    // gq/gw — the format (fill to *fill-column*) operator family.
    assert!(bound("evil-normal", "g q", r#"evil-operator "fill""#));
    assert!(bound("evil-normal", "g w", r#"evil-operator "fill-keep""#));
    assert!(bound(
        "evil-normal",
        "g shift-u",
        r#"evil-operator "upcase""#
    ));
    assert!(bound("evil-visual", "g q", "evil-visual-fill"));
    assert!(bound("evil-visual-line", "g q", "evil-visual-fill"));
    // C-r must redo — unbound it falls through to Emacs isearch-backward.
    assert!(bound("evil-normal", "ctrl-r", "redo"));
    assert!(bound("evil-normal", "shift-y", "evil-yank-line")); // Y = yy
    // Char find, repeat, word search, paragraph motion, matchit.
    assert!(bound("evil-normal", "f", "evil-find-char-forward"));
    assert!(bound("evil-normal", "t", "evil-till-char-forward"));
    assert!(bound("evil-normal", ";", "evil-find-repeat"));
    assert!(bound("evil-normal", ",", "evil-find-repeat-reverse"));
    assert!(bound("evil-normal", "*", "evil-search-word-forward"));
    assert!(bound("evil-normal", "#", "evil-search-word-backward"));
    assert!(bound("evil-normal", "{", "evil-backward-paragraph"));
    assert!(bound("evil-normal", "}", "evil-forward-paragraph"));
    assert!(bound("evil-normal", "%", "evil-matchit"));
    // Scroll/recenter, LSP conventions, macros, case/join extras.
    assert!(bound("evil-normal", "z z", "recenter"));
    assert!(bound("evil-normal", "ctrl-f", "scroll-up"));
    assert!(bound("evil-normal", "ctrl-b", "scroll-down"));
    assert!(bound("evil-normal", "g d", "lsp-find-definition"));
    assert!(bound("evil-normal", "shift-k", "lsp-hover"));
    assert!(bound("evil-normal", "q", "evil-kbd-macro-toggle"));
    assert!(bound("evil-normal", "@", "evil-macro-play %c"));
    assert!(bound("evil-normal", "\"", "evil-use-register %c"));
    assert!(bound("evil-visual", "\"", "evil-use-register %c"));
    assert!(bound("evil-insert", "ctrl-r", "evil-insert-register %c"));
    assert!(bound("evil-normal", "g shift-j", "evil-join-line-no-space"));
    assert!(bound("evil-normal", "g u", r#"evil-operator "downcase""#));
    // Visual: paste-over, case toggle, extend-flavored find.
    assert!(bound("evil-visual", "p", "evil-visual-paste"));
    assert!(bound("evil-visual", "~", "evil-visual-toggle-case"));
    assert!(bound("evil-visual", "f", "evil-find-char-forward-visual"));
    assert!(bound("evil-visual-line", "p", "evil-visual-paste"));
    // Text objects are generated into the operator keymap: spot-check.
    assert!(bound("evil-operator", "i w", r#"evil-object "i" "word""#));
    assert!(bound("evil-operator", "a (", r#"evil-object "a" "paren""#));
    assert!(bound(
        "evil-operator",
        "i \"",
        r#"evil-object "i" "dquote""#
    ));
    assert!(bound(
        "evil-visual",
        "i w",
        r#"evil-object-cmd "select" "i" "word""#
    ));
}

/// The pure wrap engine behind M-q and gq: greedy re-flow at a width,
/// keeping the first line's indentation and comment leader on every line.
#[test]
fn fill_string_wraps_indent_and_comment_leaders() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    let check = |src: &str| {
        let q = format!(r#"(if {src} "y" "n")"#);
        assert_eq!(
            engine.eval(&q).unwrap().value.as_deref(),
            Some("\"y\""),
            "{src}"
        );
    };
    // Words re-flow greedily at the width; a short paragraph is unchanged.
    check(r#"(equal? (fill-string "aaa bbb ccc ddd" 7) "aaa bbb\nccc ddd")"#);
    check(r#"(equal? (fill-string "hello world" 80) "hello world")"#);
    // The first line's indentation starts every wrapped line.
    check(r#"(equal? (fill-string "  aaa bbb ccc" 8) "  aaa\n  bbb\n  ccc")"#);
    // A comment leader continues onto wrapped lines (Vim formatoptions `q`)
    // and short comment lines join back up under it.
    check(r#"(equal? (fill-string ";; aaa bbb" 7) ";; aaa\n;; bbb")"#);
    check(r#"(equal? (fill-string ";; aaa\n;; bbb" 80) ";; aaa bbb")"#);
    // "#hashtag" is a word, not a leader (a leader needs whitespace after).
    check(r##"(equal? (fill-string "#tag word" 80) "#tag word")"##);
    // An over-long word gets its own line — never hard-broken.
    check(r#"(equal? (fill-string "aaaaaaaaaa bb" 4) "aaaaaaaaaa\nbb")"#);
    // fill-text wraps each paragraph and keeps the blank separator lines.
    check(r#"(equal? (fill-text "aaa bbb\n\nccc ddd" 3) "aaa\nbbb\n\nccc\nddd")"#);
}

/// gq end to end under the snapshot model: read the range, wrap it, issue
/// one replace-region, then park the cursor at the start.
#[test]
fn evil_gq_formats_to_fill_column() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");

    // gqq — a long line re-wraps at *fill-column* (80).
    let long = "word ".repeat(20).trim_end().to_string(); // 99 chars
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str(&format!("{long}\n")),
        point: 0,
        ..Default::default()
    });
    let cmds = engine.eval("(evil-fill-line)").unwrap().commands;
    match cmds.as_slice() {
        [
            EditorCommand::ReplaceRegion {
                start: 0,
                end: 99,
                text,
            },
            EditorCommand::GotoChar(0),
        ] => {
            assert!(text.contains('\n'), "a 99-char line should wrap: {text:?}");
            assert!(
                text.lines().all(|l| l.len() <= 80),
                "wrapped past column 80: {text:?}"
            );
            assert_eq!(
                text.split_whitespace().count(),
                20,
                "words lost in the wrap: {text:?}"
            );
        }
        other => panic!("expected ReplaceRegion + GotoChar, got {other:?}"),
    }

    // gqip — the blank-line-delimited paragraph around point re-wraps as
    // one unit; the paragraph past the blank line is untouched.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("aaa\nbbb\n\nccc\n"),
        point: 5, // inside "bbb"
        ..Default::default()
    });
    let cmds = engine.eval("(evil-fill-paragraph)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 0, end: 7, text }
            if text == "aaa bbb")
        ),
        "gqip should re-wrap exactly the first paragraph: {cmds:?}"
    );
}

/// The Emacs word/paragraph editing commands added alongside M-q: word
/// case folding, transpose-words, whitespace cleanup — all snapshot-read →
/// one replace-region.
#[test]
fn emacs_word_and_paragraph_commands() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    engine
        .eval(include_str!("../../../scheme/editing.scm"))
        .expect("editing.scm");
    let set = |text: &str, point: usize| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            ..Default::default()
        });
    };

    // M-u — upcase from point to end of word, cursor moves past it.
    set("hello world\n", 0);
    let cmds = engine.eval("(upcase-word)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 0, end: 5, text }
            if text == "HELLO")
        ),
        "upcase-word should fold the word at point: {cmds:?}"
    );

    // M-t — swap the words around point ("foo| bar" → "bar foo").
    set("foo bar\n", 3);
    let cmds = engine.eval("(transpose-words)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 0, end: 7, text }
            if text == "bar foo")
        ),
        "transpose-words should swap around point: {cmds:?}"
    );

    // M-SPC — collapse the whitespace run around point to a single space.
    set("a   b\n", 2);
    let cmds = engine.eval("(just-one-space)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 1, end: 4, text }
            if text == " ")
        ),
        "just-one-space should collapse the run: {cmds:?}"
    );

    // M-} — forward to the blank line after the paragraph.
    set("aaa\nbbb\n\nccc\n", 0);
    let cmds = engine.eval("(forward-paragraph)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(8))),
        "forward-paragraph should land on the blank line: {cmds:?}"
    );

    // C-x C-o — a run of blank lines collapses to one.
    set("aaa\n\n\n\nbbb\n", 4);
    let cmds = engine.eval("(delete-blank-lines)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 4, end: 7, text }
            if text == "\n")
        ),
        "delete-blank-lines should leave one blank line: {cmds:?}"
    );
}

/// editing-extras.scm / help-extras.scm: sexp and defun motion outside
/// Lisp, the whitespace and line utilities, counts, dabbrev, insert-char
/// and the describe-variable / describe-mode help buffers.
#[test]
fn emacs_editing_extras_commands() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "editing-extras");
    load_with_deps(&engine, "help");
    let set_in = |text: &str, point: usize, language: &str| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            language: language.into(),
            ..Default::default()
        });
    };
    let set = |text: &str, point: usize| set_in(text, point, "");
    let num = |src: &str| {
        let v = engine.eval(src).unwrap().value;
        v.as_deref()
            .and_then(|v| v.parse::<isize>().ok())
            .unwrap_or_else(|| panic!("{src} → {v:?}"))
    };
    let run = |src: &str| format!("{:?}", engine.eval(src).unwrap().commands);
    let replaced = |cmds: &str, text: &str| {
        assert!(
            cmds.contains(&format!("text: {text:?}")),
            "expected a replacement with {text:?}: {cmds}"
        )
    };

    // Sexps outside Lisp: `;` is not a comment, `'c'` is a char literal,
    // punctuation is skipped, brackets balance.
    set("foo(a, \")\"); bar 'x' baz", 0);
    assert_eq!(num("(sexp-forward-pos 0)"), 3);
    assert_eq!(num("(sexp-forward-pos 3)"), 11);
    assert_eq!(num("(sexp-forward-pos 11)"), 16);
    assert_eq!(num("(sexp-forward-pos 16)"), 20);
    assert_eq!(num("(sexp-backward-pos 11)"), 3);
    // In Lisp `;` starts a comment.
    set_in("(a ;)\n b) c", 0, "scheme");
    assert_eq!(num("(sexp-forward-pos 0)"), 9);

    // C-M-t swaps the sexps around point.
    set("a [b c] d", 7);
    replaced(&run("(transpose-sexps)"), "d [b c]");
    // C-M-SPC marks the next sexp, point staying put.
    set("(a b) c", 0);
    assert!(run("(mark-sexp)").contains("SetRegion { start: 5, end: 0 }"));

    // C-M-a / C-M-e: Lisp defuns are the top-level forms…
    set_in("(define x 1)\n\n(define (f) 2)\n", 20, "scheme");
    assert!(run("(beginning-of-defun)").contains("GotoChar(14)"));
    assert!(run("(end-of-defun)").contains("GotoChar(29)"));
    // …and without a syntax tree, top-level `{…}` blocks from their line.
    set("fn a() {\n}\nfn b() {\n  x\n}\n", 22);
    assert!(run("(beginning-of-defun)").contains("GotoChar(11)"));
    assert!(run("(mark-defun)").contains("SetRegion { start: 26, end: 11 }"));

    // With a syntax tree: function nodes are the defuns, and the tree's
    // strings and comments hide their brackets from sexp motion.
    let src = "fn a() {}\n\nfn b() {\n    let s = \"}\"; // {\n}\n";
    let rope = Rope::from_str(src);
    let mut hl = highlights::highlight::Highlighter::for_language("rust").expect("rust grammar");
    hl.set_text(&rope);
    let body = src.find("() {\n").unwrap() + 3;
    engine.set_snapshot(EditorSnapshot {
        text: rope,
        point: body + 4,
        language: "rust".into(),
        tree: hl.tree().cloned(),
        ..Default::default()
    });
    assert_eq!(
        num(&format!("(sexp-forward-pos {body})")),
        src.len() as isize - 1
    );
    assert!(run("(beginning-of-defun)").contains("GotoChar(11)"));
    assert!(run("(end-of-defun)").contains(&format!("GotoChar({})", src.len())));

    // M-\ deletes the blanks around point.
    set("a  \t b", 3);
    assert!(run("(delete-horizontal-space)").contains("start: 1, end: 5"));
    // C-S-backspace kills the line and its newline.
    set("aa\nbb\ncc", 4);
    assert!(run("(kill-whole-line)").contains("KillRegionBetween { start: 3, end: 6 }"));

    // C-x TAB with a count shifts the region's non-blank lines at once.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("a\n\n  b\nc\n"),
        region: Some((0, 7)),
        prefix_count: 2,
        ..Default::default()
    });
    replaced(&run("(indent-rigidly)"), "  a\n\n    b");

    // M-= / count-words.
    set("hello world\nfoo\n", 0);
    assert!(
        run("(count-words-region)").contains("Buffer has 2 lines, 3 words, and 16 characters.")
    );
    // C-x =.
    set("abc", 1);
    assert!(
        run("(what-cursor-position)")
            .contains("Char: b (98, #o142, #x62, U+0062) point=2 of 4 (33%) column=1"),
    );

    // Trailing whitespace, and the blank lines at the end of the buffer.
    set("a  \nb\t\n\n\n", 0);
    replaced(&run("(delete-trailing-whitespace)"), "a\nb\n");
    // flush-lines / keep-lines from point; delete-duplicate-lines.
    set("apple\nbanana\ncherry\n", 0);
    replaced(&run("(flush-lines-finish \"an\")"), "apple\ncherry\n");
    replaced(&run("(keep-lines-finish \"AN\")"), ""); // upper case: case-sensitive
    replaced(&run("(keep-lines-finish \"an\")"), "banana\n");
    set("a\nb\na\nc\nb\n", 0);
    replaced(&run("(delete-duplicate-lines)"), "a\nb\nc\n");
    // align-regexp pads before the first match on each line.
    set("a = 1\nbbb = 2\nnone\n", 0);
    replaced(
        &run("(align-regexp-finish \"=\")"),
        "a   = 1\nbbb = 2\nnone",
    );

    // M-/ expands to the nearest match, and cycles on repeat.
    set("foobar fooqux\nfo", 16);
    let cmds = run("(dabbrev-expand)");
    assert!(cmds.contains("start: 14, end: 16"), "{cmds}");
    replaced(&cmds, "fooqux");
    set("foobar fooqux\nfooqux", 20);
    replaced(&run("(dabbrev-expand)"), "foobar");
    set("foobar fooqux\nfoobar", 20);
    replaced(&run("(dabbrev-expand)"), "fo");

    // C-x 8 RET: by hex code point or by name.
    assert!(run("(insert-char-by-name \"U+00E9\")").contains("Insert(\"é\")"));
    assert!(run("(insert-char-by-name \"EM DASH\")").contains("Insert(\"—\")"));
    let cands = engine
        .eval("(insert-char-candidates \"1f600\")")
        .unwrap()
        .value;
    assert!(cands.is_some_and(|c| c.contains("U+1F600")));

    // C-h v / C-h m render help buffers.
    let cmds = run("(describe-variable-show \"*fill-column*\")");
    assert!(cmds.contains("Value: 80"), "{cmds}");
    set_in("x", 0, "rust");
    let cmds = run("(describe-mode)");
    assert!(
        cmds.contains("Major mode: fundamental  (language: rust)"),
        "{cmds}"
    );
    assert!(cmds.contains("Enabled minor modes:"), "{cmds}");
}

/// f/t char find and * word search: the scanner runs on the snapshot; the
/// arming side goes through the `read-char` capture command.
#[test]
fn evil_find_char_and_search_word() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("hello world\n"),
        point: 0,
        ..Default::default()
    });

    // Arming `f` emits the read-char capture with the dispatch callback.
    let cmds = engine.eval("(evil-find-char-forward)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::ReadChar { prompt, callback }
            if prompt == "f-" && callback == "evil-find-dispatch")),
        "f should arm a read-char capture: {cmds:?}"
    );

    // The dispatch itself: f→"o" lands ON the first o; t stops one short;
    // the visual flavor extends via select-to instead of moving.
    let cmds = engine.eval(r#"(evil-find-dispatch "o")"#).unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(4))),
        "f o should land on the o of hello: {cmds:?}"
    );
    let cmds = engine
        .eval(r#"(set! *evil-find-till* #t) (evil-find-dispatch "o")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(3))),
        "t o should stop before the o: {cmds:?}"
    );
    let cmds = engine
        .eval(r#"(set! *evil-find-till* #f) (evil-find-dispatch-visual "o")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::SelectTo(4))),
        "visual f o should extend the selection: {cmds:?}"
    );

    // Backward find with a multibyte target lands on the char's START
    // byte. (Regression: a byte-stepping scan false-matched at a
    // mid-codepoint offset — buffer-substring floors to the char start —
    // handing goto-char an unaligned position.)
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("x€éy\n"),
        point: 6, // on the y (€ is bytes 1..4, é is 4..6)
        ..Default::default()
    });
    let cmds = engine
        .eval(r#"(set! *evil-find-forward* #f) (evil-find-dispatch "€")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(1))),
        "F € must land on the char's first byte, never mid-codepoint: {cmds:?}"
    );
    engine.eval("(set! *evil-find-forward* #t)").unwrap();

    // ; repeats with the stored char, , goes the other way.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("ao bo co\n"),
        point: 4,
        ..Default::default()
    });
    engine.eval(r#"(set! *evil-find-char* "o")"#).unwrap();
    let cmds = engine.eval("(evil-find-repeat)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(7))),
        "; should repeat forward to the next o: {cmds:?}"
    );
    let cmds = engine.eval("(evil-find-repeat-reverse)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(1))),
        ", should search backward to the previous o: {cmds:?}"
    );

    // * — whole-word regex from the word at point, stored + jumped.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("foo bar foo\n"),
        point: 0,
        ..Default::default()
    });
    let cmds = engine.eval("(evil-search-word-forward)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::SetSearchQuery { query, forward: true }
            if query == "\\bfoo\\b")
        ),
        "* should store a whole-word query: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EvilSearchNext)),
        "* should jump to the next match: {cmds:?}"
    );
}

/// Text objects: word/quote/pair/paragraph ranges and the operator
/// plumbing (delete → kill ring, yank → region save, select → set-region).
#[test]
fn evil_text_objects() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");
    let set = |text: &str, point: usize| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            ..Default::default()
        });
    };

    // diw / daw — the word under point, without / with trailing space.
    set("foo bar baz\n", 5);
    let cmds = engine
        .eval(r#"(evil-object-cmd "delete" "i" "word")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 4, end: 7 })),
        "diw should kill exactly the word: {cmds:?}"
    );
    set("foo bar baz\n", 5);
    let cmds = engine
        .eval(r#"(evil-object-cmd "delete" "a" "word")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 4, end: 8 })),
        "daw should include the trailing space: {cmds:?}"
    );

    // ci" — inside the quotes; the change enters insert state.
    set("x \"abc\" y\n", 4);
    let cmds = engine
        .eval(r#"(evil-object-cmd "change" "i" "dquote")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 3, end: 6 })),
        "ci\" should kill between the quotes: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EvilInsertState)),
        "change should enter insert state: {cmds:?}"
    );

    // da( — the innermost paren pair containing point, brackets included.
    set("f(a(b)c)\n", 4);
    let cmds = engine
        .eval(r#"(evil-object-cmd "delete" "a" "paren")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 3, end: 6 })),
        "da( should take the innermost pair: {cmds:?}"
    );

    // yiw — select + kill-ring-save (registers AND clipboard), cursor back.
    set("foo bar baz\n", 5);
    let cmds = engine
        .eval(r#"(evil-object-cmd "yank" "i" "word")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::SetRegion { start: 4, end: 7 })),
        "yiw should mark the word: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::KillRingSave)),
        "yiw should save via the kill ring: {cmds:?}"
    );

    // dip — the paragraph's lines, marked line-wise for the next paste.
    set("aaa\nbbb\n\nccc\n", 5);
    let cmds = engine
        .eval(r#"(evil-object-cmd "delete" "i" "para")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 0, end: 8 })),
        "dip should kill the paragraph's lines: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EvilSetLinewise)),
        "dip is line-wise: {cmds:?}"
    );

    // % — bounce between a bracket and its match, nesting-aware.
    set("(foo)\n", 0);
    let cmds = engine.eval("(evil-matchit)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(4))),
        "% on ( should jump to ): {cmds:?}"
    );
    set("(a(b)c)\n", 6);
    let cmds = engine.eval("(evil-matchit)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(0))),
        "% on the outer ) should jump to the outer (: {cmds:?}"
    );
}

/// The Vim operator grammar: `(evil-operate op count force thunk)` turns a
/// motion result into a range with Vim's exclusive / inclusive / linewise
/// rules and applies the operator.
#[test]
fn evil_operator_grammar_ranges() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");
    let run = |text: &str, point: usize, src: &str| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            selections: vec![(point, point)],
            evil_state: "normal".into(),
            visible_lines: (0, 100),
            ..Default::default()
        });
        engine.eval(src).unwrap().commands
    };
    let op = |op: &str, count: usize, force: &str, motion: &str| {
        format!("(evil-operate \"{op}\" {count} \"{force}\" (lambda () {motion}))")
    };
    let kill = |c: &[EditorCommand], s: usize, e: usize| {
        c.iter()
            .any(|c| matches!(c, C::KillRegionBetween { start, end } if *start == s && *end == e))
    };
    // dw / 2d3w (count multiplies) / dw on a line's last word (no join).
    let c = run("foo bar", 0, &op("delete", 0, "", r#"(evil-motion "w")"#));
    assert!(kill(&c, 0, 4), "dw: {c:?}");
    let c = run(
        "a b c d e f g h",
        0,
        &op("delete", 6, "", r#"(evil-motion "w")"#),
    );
    assert!(kill(&c, 0, 12), "2d3w: {c:?}");
    let c = run(
        "foo bar\n  baz",
        4,
        &op("delete", 0, "", r#"(evil-motion "w")"#),
    );
    assert!(kill(&c, 4, 7), "dw at eol: {c:?}");
    // cw is ce from inside a word, and enters Insert.
    let c = run(
        "hello world",
        0,
        &op("change", 0, "", r#"(evil-motion "w")"#),
    );
    assert!(kill(&c, 0, 5), "cw: {c:?}");
    assert!(c.iter().any(|c| matches!(c, C::EvilInsertState)), "{c:?}");
    // e is inclusive; ge inclusive backward; $ to the line end.
    let c = run("foo bar", 0, &op("delete", 0, "", r#"(evil-motion "e")"#));
    assert!(kill(&c, 0, 3), "de: {c:?}");
    let c = run("foo bar", 4, &op("delete", 0, "", r#"(evil-motion "ge")"#));
    assert!(kill(&c, 2, 5), "dge: {c:?}");
    let c = run(
        "abc def\nx",
        2,
        &op("delete", 0, "", r#"(evil-motion "$")"#),
    );
    assert!(kill(&c, 2, 7), "d$: {c:?}");
    // j / dd / 3dd are linewise.
    let c = run("a\nb\nc\n", 0, &op("delete", 0, "", r#"(evil-motion "j")"#));
    assert!(kill(&c, 0, 4), "dj: {c:?}");
    assert!(c.iter().any(|c| matches!(c, C::EvilSetLinewise)), "{c:?}");
    let c = run(
        "a\nb\nc\nd\n",
        0,
        &op("delete", 3, "", r#"(evil-motion "line")"#),
    );
    assert!(kill(&c, 0, 6), "3dd: {c:?}");
    // d} from a paragraph's first column turns linewise (Vim's rule).
    let c = run(
        "aa\nbb\n\ncc\n",
        0,
        &op("delete", 0, "", r#"(evil-motion "}")"#),
    );
    assert!(kill(&c, 0, 6), "d}}: {c:?}");
    // f / t (inclusive, via the captured char), and the search motion.
    let c = run(
        "abcdef",
        0,
        &op("delete", 0, "", r#"(evil-motion-find "f" "d")"#),
    );
    assert!(kill(&c, 0, 4), "dfd: {c:?}");
    let c = run(
        "abcdef",
        0,
        &op("delete", 0, "", r#"(evil-motion-find "t" "d")"#),
    );
    assert!(kill(&c, 0, 3), "dtd: {c:?}");
    let c = run(
        "abcdef",
        5,
        &op("delete", 0, "", r#"(evil-motion-find "F" "b")"#),
    );
    assert!(kill(&c, 1, 5), "dFb: {c:?}");
    let c = run(
        "foo bar",
        0,
        &op("delete", 0, "", r#"(evil-motion-search "bar" #t)"#),
    );
    assert!(kill(&c, 0, 4), "d/bar: {c:?}");
    // Text objects, case operators, forced linewise.
    let c = run(
        "foo bar baz",
        5,
        &op("delete", 0, "", r#"(evil-object "i" "word")"#),
    );
    assert!(kill(&c, 4, 7), "diw: {c:?}");
    let c = run(
        "foo bar",
        0,
        &op("upcase", 0, "", r#"(evil-object "i" "word")"#),
    );
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { start: 0, end: 3, text } if text == "FOO")),
        "gUiw: {c:?}"
    );
    let c = run(
        "ab cd\nef\n",
        0,
        &op("delete", 0, "V", r#"(evil-motion "w")"#),
    );
    assert!(kill(&c, 0, 6), "dVw: {c:?}");
    // dvj: charwise, exclusive, keeping the column.
    let c = run(
        "abc\ndef\n",
        1,
        &op("delete", 0, "v", r#"(evil-motion "j")"#),
    );
    assert!(kill(&c, 1, 5), "dvj: {c:?}");
    // yy keeps the cursor; >j shifts two lines through the indent command.
    let c = run("a\nb\nc", 0, &op("yank", 2, "", r#"(evil-motion "line")"#));
    assert!(
        c.iter()
            .any(|c| matches!(c, C::SetRegion { start: 0, end: 4 })),
        "2yy: {c:?}"
    );
    let c = run("a\nb\nc\n", 0, &op("indent", 0, "", r#"(evil-motion "j")"#));
    assert!(c.iter().any(|c| matches!(c, C::IndentRegion)), ">j: {c:?}");
    // A failed motion (dh at column 0) does nothing — and c doesn't insert.
    let c = run("abc", 0, &op("change", 0, "", r#"(evil-motion "h")"#));
    assert!(
        !c.iter()
            .any(|c| matches!(c, C::EvilInsertState | C::KillRegionBetween { .. })),
        "ch at bol: {c:?}"
    );
    // dG / d3G — linewise to the last / third line.
    let c = run(
        "a\nb\nc\nd\n",
        0,
        &op("delete", 3, "", r#"(evil-motion "G")"#),
    );
    assert!(kill(&c, 0, 6), "d3G: {c:?}");
    // ) — sentence motion.
    let c = run(
        "One two. Three four.",
        0,
        &op("delete", 0, "", r#"(evil-motion ")")"#),
    );
    assert!(kill(&c, 0, 9), "d): {c:?}");
    // Visual-mode operator: gU on the selection, then back to Normal.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("abc def"),
        point: 2,
        region: Some((0, 3)),
        evil_state: "visual".into(),
        ..Default::default()
    });
    let c = engine
        .eval(r#"(evil-visual-operator "upcase")"#)
        .unwrap()
        .commands;
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { start: 0, end: 3, text } if text == "ABC")),
        "visual gU: {c:?}"
    );
    assert!(c.iter().any(|c| matches!(c, C::EvilNormalState)), "{c:?}");
}

/// Tree-sitter text objects and motions, the gc comment operator, ]d,
/// and C-a / C-x — against real parse trees.
#[test]
fn evil_tree_sitter_objects_and_extras() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");
    let src = "fn alpha(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n// one\n// two\nstruct S {\n    x: i32,\n}\n\nfn beta() {}\n";
    let set = |lang: &str, text: &str, point: usize| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            selections: vec![(point, point)],
            language: lang.into(),
            major_mode: lang.into(),
            tree: highlights::parse_tree(lang, text),
            ..Default::default()
        });
    };
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap_or_default();
    let at = |needle: &str| src.find(needle).unwrap();
    // af: the whole function, linewise; if: the body lines.
    set("rust", src, at("a + b"));
    let fn_end = at("}\n\n// one") + 2;
    assert_eq!(
        val(r#"(evil-object-range-typed "a" "function")"#),
        format!("(\"line\" 0 {fn_end})")
    );
    assert_eq!(
        val(r#"(evil-object-range-typed "i" "function")"#),
        format!("(\"line\" {} {})", at("    a + b"), at("}\n\n// one"))
    );
    // aa / ia on a parameter: the last one takes the comma before it.
    set("rust", src, at("b: i32"));
    assert_eq!(
        val(r#"(evil-object-range-typed "i" "argument")"#),
        format!("(\"char\" {} {})", at("b: i32"), at("b: i32") + 6)
    );
    assert_eq!(
        val(r#"(evil-object-range-typed "a" "argument")"#),
        format!("(\"char\" {} {})", at(", b: i32"), at("b: i32") + 6)
    );
    set("rust", src, at("a: i32"));
    assert_eq!(
        val(r#"(evil-object-range-typed "a" "argument")"#),
        format!("(\"char\" {} {})", at("a: i32"), at("b: i32"))
    );
    // ac: the struct; a/: both adjacent line comments.
    set("rust", src, at("x: i32"));
    assert_eq!(
        val(r#"(evil-object-range-typed "a" "class")"#),
        format!("(\"line\" {} {})", at("struct S"), at("}\n\nfn beta") + 2)
    );
    set("rust", src, at("one"));
    assert_eq!(
        val(r#"(evil-object-range-typed "a" "comment")"#),
        format!("(\"line\" {} {})", at("// one"), at("struct S"))
    );
    // ]m from the top lands on beta; daf deletes alpha linewise.
    set("rust", src, 0);
    assert_eq!(
        val(r#"(evil-ts-motion-target "function" #t #f 1)"#),
        at("fn beta").to_string()
    );
    set("rust", src, at("a + b"));
    let c = engine
        .eval(r#"(evil-operate "delete" 0 "" (lambda () (evil-object "a" "function")))"#)
        .unwrap()
        .commands;
    assert!(
        c.iter()
            .any(|c| matches!(c, C::KillRegionBetween { start: 0, end } if *end == fn_end)),
        "daf: {c:?}"
    );
    // gc / gcc: comment at the shallowest indent, then uncomment.
    set("python", "a\n  b\n", 0);
    let c = engine.eval("(evil-comment-lines 0 6)").unwrap().commands;
    assert!(
        c.iter().any(
            |c| matches!(c, C::ReplaceRegion { start: 0, end: 5, text } if text == "# a\n#   b")
        ),
        "gc: {c:?}"
    );
    set("python", "# a\n  # b\n", 0);
    let c = engine.eval("(evil-comment-lines 0 10)").unwrap().commands;
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { text, .. } if text == "a\n  b")),
        "gc uncomment: {c:?}"
    );
    // C-a / C-x: decimal (signed), hex keeping width/case, x-1 is not -1.
    let inc = |text: &str, point: usize, delta: i64| {
        set("rust", text, point);
        engine
            .eval(&format!("(evil-increment-by {delta})"))
            .unwrap()
            .commands
    };
    let c = inc("x = 9;", 0, 1);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { start: 4, end: 5, text } if text == "10")),
        "{c:?}"
    );
    let c = inc("v -5 w", 0, 3);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { start: 2, end: 4, text } if text == "-2")),
        "{c:?}"
    );
    let c = inc("n = 0x0f", 0, 1);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { text, .. } if text == "0x10")),
        "{c:?}"
    );
    let c = inc("n = 0xFF", 0, 1);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { text, .. } if text == "0x100")),
        "{c:?}"
    );
    let c = inc("x-1", 0, 1);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::ReplaceRegion { start: 2, end: 3, text } if text == "2")),
        "{c:?}"
    );
    // ]d: the next diagnostic's position.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("aaa\nbbb\nccc\n"),
        point: 0,
        diagnostics: vec!["2\t1\terror\tboom".into(), "1\t0\twarning\tw".into()],
        ..Default::default()
    });
    let c = engine.eval("(evil-next-diagnostic)").unwrap().commands;
    assert!(c.iter().any(|c| matches!(c, C::GotoChar(4))), "]d: {c:?}");
}

/// More Scheme-side coverage for the late additions: Lisp function objects
/// (by form head), visual C-a progressive, and the fold z-commands.
#[test]
fn evil_lisp_objects_visual_increment_and_folds() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    // af in Scheme: the enclosing (define …), not the inner (+ a b).
    let text = "(define (f a b)\n  (+ a b))\n";
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str(text),
        point: text.find("+ a").unwrap(),
        language: "scheme".into(),
        tree: highlights::parse_tree("scheme", text),
        ..Default::default()
    });
    assert_eq!(
        engine
            .eval(r#"(evil-object-range-typed "a" "function")"#)
            .unwrap()
            .value
            .as_deref(),
        Some(format!("(\"line\" 0 {})", text.len()).as_str())
    );
    // ia in Scheme: an operand, not the operator.
    assert_eq!(
        engine
            .eval(r#"(evil-object-range-typed "i" "argument")"#)
            .unwrap()
            .value
            .as_deref(),
        Some(
            format!(
                "(\"char\" {} {})",
                text.rfind("a b)").unwrap(),
                text.rfind("a b)").unwrap() + 1
            )
            .as_str()
        )
    );
    // Visual g C-a over three lines: +1, +2, +3.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("x 0\nx 0\nx 0\n"),
        point: 0,
        region: Some((0, 11)),
        evil_state: "visual-line".into(),
        ..Default::default()
    });
    let c = engine
        .eval("(evil-visual-increment-progressive)")
        .unwrap()
        .commands;
    let reps: Vec<(usize, String)> = c
        .iter()
        .filter_map(|c| match c {
            C::ReplaceRegion { start, text, .. } => Some((*start, text.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        reps,
        vec![
            (10, "3".to_string()),
            (6, "2".to_string()),
            (2, "1".to_string())
        ],
        "{c:?}"
    );
    // zc inside an indented block closes its header's fold.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("a:\n  b\n  c\nd\n"),
        point: 5,
        line: 1,
        name: "f.py".into(),
        ..Default::default()
    });
    let c = engine.eval("(fold-close-at-point)").unwrap().commands;
    assert!(
        c.iter().any(|c| matches!(c, C::FoldLines { .. })),
        "zc should fold the block: {c:?}"
    );
    // `r` resolves to a replayable, count-aware command.
    assert!(matches!(
        engine.eval(r#"(evil-replace-with "x")"#).unwrap().commands.as_slice(),
        [C::EvilReplaceWith(ch)] if ch == "x"
    ));
}

#[test]
fn evil_leader_key_configurable() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");

    // Default leader is SPC: a global leader binding lands under "space …".
    let cmds = engine
        .eval(r#"(evil-leader-set "n n" "next-buffer")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::DefineKey(m, s, cmd)
            if m == "evil-normal" && s == "space n n" && cmd == "next-buffer")),
        "default leader should expand to 'space n n': {cmds:?}"
    );
    // …and the same chord lands in the "evil-leader" map (special buffers,
    // terminals, Insert) under both the leader and the alt leader.
    for (map, seq) in [
        ("evil-leader", "space n n"),
        ("evil-leader", "alt-space n n"),
        ("evil-normal", "alt-space n n"),
    ] {
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::DefineKey(m, s, cmd)
                if m == map && s == seq && cmd == "next-buffer")),
            "expected {seq} in {map}: {cmds:?}"
        );
    }

    // Disabling the alt leader drops the alt sequences.
    engine.eval(r#"(evil-set-leader-alt "")"#).expect("alt off");
    let cmds = engine
        .eval(r#"(evil-leader-set "n p" "previous-buffer")"#)
        .unwrap()
        .commands;
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EditorCommand::DefineKey(_, s, _)
            if s.starts_with("alt-space"))),
        "no alt-leader bindings once disabled: {cmds:?}"
    );

    // Changing the leader moves subsequent bindings to the new prefix; a
    // per-mode leader binding scopes to "evil-normal:<mode>".
    engine
        .eval(r#"(evil-set-leader "comma")"#)
        .expect("set leader");
    let cmds = engine
        .eval(
            r#"(evil-leader-set-for-modes '("rust")
                 (list (cons "g r" "lsp-rename")))"#,
        )
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::DefineKey(m, s, cmd)
            if m == "evil-normal:rust" && s == "comma g r" && cmd == "lsp-rename")),
        "reconfigured leader should expand to 'comma g r' in rust map: {cmds:?}"
    );
}

#[test]
fn evil_collection_overlays_special_modes() {
    let (engine, _rx) = ScriptEngine::new();
    // evil.scm calls `(evil-collection-init)` at load, populating the
    // `evil-normal:<mode>` overlay keymaps for every special mode.
    let cmds: Vec<_> = crate::runtime::script_with_deps("evil")
        .into_iter()
        .flat_map(|s| engine.eval(s).unwrap().commands)
        .collect();
    for (mode, key, cmd) in [
        ("evil-normal:magit-status", "j", "next-line"),
        ("evil-normal:magit-status", "k", "previous-line"),
        ("evil-normal:dired-mode", "k", "previous-line"),
    ] {
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::DefineKey(m, s, x)
                if m == mode && s == key && x == cmd)),
            "evil-collection-init should bind {key}->{cmd} in {mode}"
        );
    }

    // The overlay is configurable from Scheme — extend the mode list and
    // re-run, and a newly added mode gets the same motion.
    let cmds = engine
        .eval(
            r#"(begin
                 (set! *evil-collection-modes* (cons "my-mode" *evil-collection-modes*))
                 (evil-collection-init))"#,
        )
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::DefineKey(m, s, x)
            if m == "evil-normal:my-mode" && s == "j" && x == "next-line")),
        "re-running evil-collection-init should cover newly added modes"
    );
}

#[test]
fn evil_visual_block_commands_resolve() {
    let (engine, _rx) = ScriptEngine::new();
    // `C-v` enters block-wise Visual.
    assert!(matches!(
        engine
            .eval("(evil-visual-block-state)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilVisualBlockState]
    ));
    // The block operators: insert/append down a column, delete, yank.
    assert!(matches!(
        engine
            .eval("(evil-block-insert)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilBlockInsert]
    ));
    assert!(matches!(
        engine
            .eval("(evil-block-append)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilBlockAppend]
    ));
    assert!(matches!(
        engine
            .eval("(evil-block-delete)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilBlockDelete]
    ));
    assert!(matches!(
        engine
            .eval("(evil-block-yank)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilBlockYank]
    ));
}

#[test]
fn evil_state_and_composite_operators() {
    let (engine, _rx) = ScriptEngine::new();
    // State commands enqueue.
    assert!(matches!(
        engine.eval("(evil-mode)").unwrap().commands.as_slice(),
        [EditorCommand::EvilMode]
    ));
    // The composite-operator pattern evil.scm uses: one Scheme fn enqueues
    // several commands, applied in order (here: `a` = append).
    engine
        .eval("(define (evil-append) (forward-char) (evil-insert-state))")
        .unwrap();
    assert!(matches!(
        engine.eval("(evil-append)").unwrap().commands.as_slice(),
        [EditorCommand::ForwardChar, EditorCommand::EvilInsertState]
    ));
}

/// Registers and register macros: `"x`, `C-r x`, `qx` / `q`, `@x` reach
/// their editor commands.
#[test]
fn evil_registers_and_macro_commands() {
    let (engine, _rx) = ScriptEngine::new();
    load_with_deps(&engine, "evil");
    let c = engine.eval(r#"(evil-use-register "a")"#).unwrap().commands;
    assert!(matches!(c.as_slice(), [EditorCommand::EvilUseRegister(r)] if r == "a"));
    let c = engine.eval(r#"(evil-macro-play "q")"#).unwrap().commands;
    assert!(matches!(c.as_slice(), [EditorCommand::EvilMacroPlay(r)] if r == "q"));
    // `q` arms a register read when idle, and stops a recording otherwise.
    engine.set_snapshot(EditorSnapshot::default());
    let c = engine.eval("(evil-kbd-macro-toggle)").unwrap().commands;
    assert!(
        c.iter().any(|c| matches!(c, EditorCommand::ReadChar { callback, .. } if callback == "evil-macro-record")),
        "{c:?}"
    );
    engine.set_snapshot(EditorSnapshot {
        kbd_macro_recording: true,
        ..Default::default()
    });
    let c = engine.eval("(evil-kbd-macro-toggle)").unwrap().commands;
    assert!(
        matches!(c.as_slice(), [EditorCommand::EndKbdMacro]),
        "{c:?}"
    );
}

/// Marks: bindings, the mark motions under an operator (`d'a` linewise,
/// `` d`a `` exclusive), and the jump-command registry.
#[test]
fn evil_marks_and_jump_commands() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    let cmds: Vec<_> = crate::runtime::script_with_deps("evil")
        .into_iter()
        .flat_map(|s| engine.eval(s).expect("evil dep").commands)
        .collect();
    let bound = |mode: &str, chord: &str, to: &str| {
        cmds.iter()
            .any(|c| matches!(c, C::DefineKey(m, s, cmd) if m == mode && s == chord && cmd == to))
    };
    assert!(bound("evil-normal", "m", "evil-set-mark %c"));
    assert!(bound("evil-normal", "'", "evil-goto-mark-line %c"));
    assert!(bound("evil-normal", "`", "evil-goto-mark %c"));
    assert!(bound("evil-operator", "'", "evil-motion-mark %c #f"));
    assert!(bound("evil-normal", "g v", "evil-reselect-visual"));
    // The jump list: C-o back, C-i forward (TAB falls back to it in Rust).
    assert!(bound("evil-normal", "ctrl-o", "evil-jump-backward"));
    assert!(bound("evil-normal", "ctrl-i", "evil-jump-forward"));
    // C-w window commands.
    assert!(bound("evil-normal", "ctrl-w h", "windmove-left"));
    assert!(bound("evil-normal", "ctrl-w ctrl-l", "windmove-right"));
    assert!(bound("evil-normal", "ctrl-w =", "balance-windows"));
    assert!(bound(
        "evil-normal",
        "ctrl-w shift-k",
        "evil-window-move-very-top"
    ));
    assert!(bound("evil-normal", "ctrl-w o", "delete-other-windows"));
    // Ex: & / g& repeat the last :s; `:` from Visual.
    assert!(bound("evil-normal", "&", r#"evil-ex "s""#));
    assert!(bound("evil-normal", "g &", r#"evil-ex "%&&""#));
    assert!(bound("evil-visual-line", ":", "evil-ex-command"));
    // Tree-sitter motions / objects, diagnostics, folds, C-a, gc.
    assert!(bound("evil-normal", "] m", "evil-next-function-start"));
    assert!(bound("evil-normal", "[ [", "evil-previous-class-start"));
    assert!(bound(
        "evil-operator",
        "] m",
        r#"evil-ts-motion "function" #t #f"#
    ));
    assert!(bound(
        "evil-operator",
        "a f",
        r#"evil-object "a" "function""#
    ));
    assert!(bound(
        "evil-visual",
        "i a",
        r#"evil-object-cmd "select" "i" "argument""#
    ));
    assert!(bound("evil-normal", "] d", "evil-next-diagnostic"));
    assert!(bound("evil-normal", "z c", "fold-close-at-point"));
    assert!(bound("evil-normal", "z shift-m", "fold-all"));
    assert!(bound("evil-normal", "ctrl-a", "evil-increment"));
    assert!(bound(
        "evil-visual",
        "g ctrl-a",
        "evil-visual-increment-progressive"
    ));
    assert!(bound("evil-normal", "g c", r#"evil-operator "comment""#));
    for jump in [
        "evil-goto-last-line",
        "evil-search-next",
        "evil-matchit",
        "lsp-find-definition",
    ] {
        assert!(
            cmds.iter()
                .any(|c| matches!(c, C::SetJumpCommand(n) if n == jump)),
            "{jump} should be a jump command"
        );
    }
    let run = |src: &str| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str("aa\nbb\ncc\ndd\n"),
            point: 1,
            marks: vec![("a".into(), 7)],
            ..Default::default()
        });
        engine.eval(src).unwrap().commands
    };
    let c = run(r#"(evil-operate "delete" 0 "" (lambda () (evil-motion-mark "a" #f)))"#);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::KillRegionBetween { start: 0, end: 9 })),
        "d'a: {c:?}"
    );
    let c = run(r#"(evil-operate "delete" 0 "" (lambda () (evil-motion-mark "a" #t)))"#);
    assert!(
        c.iter()
            .any(|c| matches!(c, C::KillRegionBetween { start: 1, end: 7 })),
        "d`a: {c:?}"
    );
    // An unset mark fails the motion: nothing happens.
    let c = run(r#"(evil-operate "delete" 0 "" (lambda () (evil-motion-mark "b" #t)))"#);
    assert!(
        !c.iter().any(|c| matches!(c, C::KillRegionBetween { .. })),
        "{c:?}"
    );
}

#[test]
fn evil_visual_line_commands_resolve() {
    let (engine, _rx) = ScriptEngine::new();
    // `V` enters line-wise Visual.
    assert!(matches!(
        engine
            .eval("(evil-visual-line-state)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilVisualLineState]
    ));
    // Blockwise insert (`I`) and append (`A`) over the selection.
    assert!(matches!(
        engine
            .eval("(evil-visual-insert)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilVisualInsert]
    ));
    assert!(matches!(
        engine
            .eval("(evil-visual-append)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::EvilVisualAppend]
    ));
    // The line-wise delete/yank pattern from evil.scm: kill, mark line-wise,
    // return to Normal (so a following `p` pastes the vim way).
    engine
        .eval(
            "(define (evil-visual-line-delete) \
               (kill-region) (evil-set-linewise) (evil-normal-state))",
        )
        .unwrap();
    assert!(matches!(
        engine
            .eval("(evil-visual-line-delete)")
            .unwrap()
            .commands
            .as_slice(),
        [
            EditorCommand::KillRegion,
            EditorCommand::EvilSetLinewise,
            EditorCommand::EvilNormalState
        ]
    ));
}

/// Helix selection-first motions read every selection from the snapshot and
/// hand a new set back via `set-selections` — the multi-selection core that
/// scheme/helix.scm drives. Exercised end to end through the engine.
#[test]
fn helix_selection_motions_drive_set_selections() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    // "hello world\n" is 12 bytes; the second line starts at byte 12.
    let set = |sels: Vec<(usize, usize)>| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str("hello world\nsecond line\n"),
            selections: sels,
            ..Default::default()
        });
    };
    let sels = |src: &str| match engine.eval(src).unwrap().commands.as_slice() {
        [EditorCommand::SetSelections(p)] => p.clone(),
        other => panic!("expected one SetSelections, got {other:?}"),
    };

    // `l` collapses to a bare cursor one grapheme right.
    set(vec![(0, 0)]);
    assert_eq!(sels("(helix-char-right)"), vec![(1, 1)]);

    // `w` selects from the caret to the next word start: "hello " = (0, 6).
    set(vec![(0, 0)]);
    assert_eq!(sels("(helix-word-next)"), vec![(0, 6)]);

    // On a line's last word it stops before the newline, as Helix does...
    set(vec![(6, 6)]);
    assert_eq!(sels("(helix-word-next)"), vec![(6, 11)]);
    // ...and from there the next `w` skips the break to the next word.
    set(vec![(6, 11)]);
    assert_eq!(sels("(helix-word-next)"), vec![(12, 19)]);
    set(vec![(6, 6)]);
    assert_eq!(sels("(helix-bigword-next)"), vec![(6, 11)]);

    // Two selections move independently — the whole point of multi-selection.
    set(vec![(0, 0), (12, 12)]);
    assert_eq!(sels("(helix-char-right)"), vec![(1, 1), (13, 13)]);

    // Extend mode keeps each anchor and grows only the head.
    set(vec![(0, 0)]);
    engine.eval("(set! *helix-extend* #t)").unwrap();
    assert_eq!(sels("(helix-char-right)"), vec![(0, 1)]);
    engine.eval("(set! *helix-extend* #f)").unwrap();
}

/// Helix `gq` (`:reflow` on a key): each selection expands to whole lines,
/// re-wraps at *fill-column*, and leaves a bare cursor at the block start.
#[test]
fn helix_reflow_wraps_selected_lines() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    engine.eval("(set! *fill-column* 4)").unwrap();
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("aaa bbb\n"),
        selections: vec![(0, 0)],
        ..Default::default()
    });
    let cmds = engine.eval("(helix-reflow)").unwrap().commands;
    match cmds.as_slice() {
        [
            EditorCommand::ReplaceRegion {
                start: 0,
                end: 7,
                text,
            },
            EditorCommand::SetSelections(sels),
        ] => {
            assert_eq!(text, "aaa\nbbb");
            assert_eq!(sels, &[(0, 0)]);
        }
        other => panic!("expected ReplaceRegion + SetSelections, got {other:?}"),
    }
}

/// The Helix additions: I/A line inserts, select-all, join, case fold, and
/// selection-first char find — all through the multi-selection plumbing.
#[test]
fn helix_line_inserts_join_case_and_find() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let set = |text: &str, sels: Vec<(usize, usize)>| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            selections: sels,
            ..Default::default()
        });
    };

    // I / A — one cursor per line at first non-blank / line end, then insert.
    set("  foo\nbar\n", vec![(3, 3), (8, 8)]);
    let cmds = engine.eval("(helix-insert-line-start)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(2, 2), (6, 6)])),
        "I should land on each line's first non-blank: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EvilInsertState)),
        "I should enter insert: {cmds:?}"
    );
    set("  foo\nbar\n", vec![(3, 3), (8, 8)]);
    let cmds = engine.eval("(helix-append-line-end)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(5, 5), (9, 9)])),
        "A should land on each line end: {cmds:?}"
    );

    // % — the whole buffer as one selection.
    set("hello\n", vec![(0, 0)]);
    let cmds = engine.eval("(helix-select-all)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(0, 6)])),
        "% should select the whole buffer: {cmds:?}"
    );

    // J — a bare cursor joins the next line up (single-line block extends).
    set("aaa\nbbb\n", vec![(0, 0)]);
    let cmds = engine.eval("(helix-join-lines)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 0, end: 7, text }
            if text == "aaa bbb")
        ),
        "J should join the two lines: {cmds:?}"
    );

    // ~ — toggle case of each selection's text.
    set("aBc\n", vec![(0, 3)]);
    let cmds = engine.eval("(helix-switch-case)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ReplaceRegion { start: 0, end: 3, text }
            if text == "AbC")
        ),
        "~ should toggle the selection's case: {cmds:?}"
    );

    // f — every head selects to the found char on its own line.
    set("hello world\n", vec![(0, 0)]);
    engine
        .eval("(set! *helix-find-till* #f) (set! *helix-find-forward* #t)")
        .unwrap();
    let cmds = engine
        .eval(r#"(helix-find-dispatch "o")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(0, 5)])),
        "f o should select through the o (Helix includes the target): {cmds:?}"
    );
}

/// Regression tests for the Vim/Helix audit: operator ranges, counts
/// (`(prefix-count)`), EOF linewise deletes, and Helix's cursor-on-last-char
/// model. Each case checks the commands a Scheme command queues against a
/// snapshot.
#[test]
fn modal_audit_operator_ranges_and_counts() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let run = |text: &str, point: usize, count: usize, src: &str| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            selections: vec![(point, point)],
            prefix_count: count,
            ..Default::default()
        });
        engine.eval(src).unwrap().commands
    };
    let has = |cmds: &[EditorCommand], want: &dyn Fn(&EditorCommand) -> bool| cmds.iter().any(want);

    // cw changes the whole word — also from its last char.
    let c = run("hello world", 0, 0, "(evil-change-word)");
    assert!(
        has(&c, &|c| matches!(
            c,
            C::KillRegionBetween { start: 0, end: 5 }
        )),
        "{c:?}"
    );
    let c = run("hello world", 4, 0, "(evil-change-word)");
    assert!(
        has(&c, &|c| matches!(
            c,
            C::KillRegionBetween { start: 4, end: 5 }
        )),
        "{c:?}"
    );

    // dw on a line's last word stops at the line end (no join).
    let c = run("foo bar\n  baz", 4, 0, "(evil-delete-word)");
    assert!(
        has(&c, &|c| matches!(
            c,
            C::KillRegionBetween { start: 4, end: 7 }
        )),
        "{c:?}"
    );

    // dd on a last line with no newline takes the newline before it.
    let c = run("a\nb", 2, 0, "(evil-delete-line)");
    assert!(
        has(&c, &|c| matches!(
            c,
            C::KillRegionBetween { start: 2, end: 3 }
        )),
        "{c:?}"
    );
    assert!(
        has(&c, &|c| matches!(c, C::DeleteRegion { start: 1, end: 2 })),
        "{c:?}"
    );

    // 3dd / 2yy cover several lines in ONE kill.
    let c = run("a\nb\nc\nd\n", 0, 3, "(evil-delete-line)");
    assert!(
        has(&c, &|c| matches!(
            c,
            C::KillRegionBetween { start: 0, end: 6 }
        )),
        "{c:?}"
    );
    let c = run("a\nb\nc", 0, 2, "(evil-yank-line)");
    assert!(
        has(&c, &|c| matches!(c, C::SetRegion { start: 0, end: 4 })),
        "{c:?}"
    );
    assert!(
        has(&c, &|c| matches!(c, C::GotoChar(0))),
        "yy keeps the cursor: {c:?}"
    );

    // 2G — line 2's first non-blank; plain G still means the last line.
    let c = run("a\n  b\nc\n", 0, 2, "(evil-goto-last-line)");
    assert!(has(&c, &|c| matches!(c, C::GotoChar(4))), "{c:?}");
    let c = run("a\n  b\nc\n", 0, 0, "(evil-goto-last-line)");
    assert!(has(&c, &|c| matches!(c, C::GotoChar(6))), "{c:?}");

    // 3x — three chars, clamped to the line.
    let c = run("abcd\n", 2, 3, "(evil-delete-char)");
    assert!(
        has(&c, &|c| matches!(
            c,
            C::KillRegionBetween { start: 2, end: 4 }
        )),
        "{c:?}"
    );

    // J adds no space before `)`; normally one.
    let c = run("foo\n  )bar\n", 0, 0, "(evil-join-line)");
    assert!(
        has(
            &c,
            &|c| matches!(c, C::ReplaceRegion { start: 3, end: 6, text } if text.is_empty())
        ),
        "{c:?}"
    );
    let c = run("foo\nbar\nbaz\n", 0, 3, "(evil-join-line)");
    assert_eq!(
        c.iter()
            .filter(|c| matches!(c, C::ReplaceRegion { text, .. } if text == " "))
            .count(),
        2,
        "3J joins three lines: {c:?}"
    );
    // J and gJ at the last line before a trailing EOF newline must be no-ops.
    let c = run("last line\n", 0, 0, "(evil-join-line)");
    assert!(
        c.is_empty(),
        "J at EOF trailing newline must not delete trailing newline: {c:?}"
    );
    let c = run("last line\n", 0, 0, "(evil-join-line-no-space)");
    assert!(
        c.is_empty(),
        "gJ at EOF trailing newline must not delete trailing newline: {c:?}"
    );
    // 5J on a 2-line file joins the 2 lines and keeps the trailing EOF newline.
    let c = run("a\nb\n", 0, 5, "(evil-join-line)");
    assert_eq!(
        c.iter()
            .filter(|c| matches!(c, C::ReplaceRegion { .. }))
            .count(),
        1,
        "5J on 2 lines should only join once, keeping trailing EOF newline: {c:?}"
    );

    // `join-line` pulls the next line up, but is a no-op on the last line
    // before a trailing EOF newline (must not turn `\n` into `" "`).
    let c = run("first\n  second\n", 0, 0, "(join-line)");
    assert!(
        has(
            &c,
            &|c| matches!(c, C::ReplaceRegion { start: 5, end: 8, text } if text == " ")
        ),
        "{c:?}"
    );
    let c = run("only line\n", 0, 0, "(join-line)");
    assert!(
        c.is_empty(),
        "join-line at EOF trailing newline must be a no-op: {c:?}"
    );

    // `transpose-lines` must not pull a line outside a narrowed region.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("outside\ninside\nsecond\n"),
        point: 8,
        narrow: Some((8, 22)),
        ..Default::default()
    });
    let c = engine.eval("(transpose-lines)").unwrap().commands;
    assert!(
        c.is_empty(),
        "transpose-lines at start of narrowed region must be a no-op: {c:?}"
    );

    // viw selects the word, cursor ON its last char (Visual is inclusive).
    let c = run("foo bar", 1, 0, r#"(evil-object-cmd "select" "i" "word")"#);
    assert!(
        has(&c, &|c| matches!(c, C::SetRegion { start: 0, end: 2 })),
        "{c:?}"
    );

    // `#` mid-word searches back from the word start.
    let c = run("foo bar foo", 9, 0, "(evil-search-word-backward)");
    assert!(has(&c, &|c| matches!(c, C::GotoChar(8))), "{c:?}");

    // 2f. — the second match.
    run("a.b.c", 0, 2, "(set! *evil-find-count* (evil-count))");
    engine
        .eval("(set! *evil-find-till* #f) (set! *evil-find-forward* #t)")
        .unwrap();
    let c = engine.eval(r#"(evil-find-dispatch ".")"#).unwrap().commands;
    assert!(has(&c, &|c| matches!(c, C::GotoChar(3))), "{c:?}");

    // --- Helix: the cursor is ON a selection's last char -----------------
    let sel = |text: &str, sels: Vec<(usize, usize)>, src: &str| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            selections: sels,
            ..Default::default()
        });
        engine.eval(src).unwrap().commands
    };
    let sels_of = |c: &[EditorCommand]| {
        c.iter()
            .find_map(|c| match c {
                C::SetSelections(p) => Some(p.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no SetSelections in {c:?}"))
    };
    let text = "hello world\nsecond line\n";
    // e includes the word's last char.
    assert_eq!(
        sels_of(&sel(text, vec![(0, 0)], "(helix-word-end)")),
        vec![(0, 5)]
    );
    // b from a bare cursor mid-word keeps the cursor char.
    assert_eq!(
        sels_of(&sel(text, vec![(13, 13)], "(helix-word-prev)")),
        vec![(14, 12)]
    );
    // gl lands on the last char, not the newline.
    assert_eq!(
        sels_of(&sel(text, vec![(0, 0)], "(helix-goto-line-end)")),
        vec![(10, 10)]
    );
    // a on a bare cursor appends AFTER the char.
    assert_eq!(
        sels_of(&sel(text, vec![(0, 0)], "(helix-append-after)")),
        vec![(1, 1)]
    );
    // x then A appends on the SELECTED line, not the next one.
    assert_eq!(
        sels_of(&sel(text, vec![(0, 12)], "(helix-append-line-end)")),
        vec![(11, 11)]
    );
    // x then o collapses to a bare cursor before opening the line (no delete).
    let c = sel(text, vec![(0, 12)], "(helix-open-below)");
    assert_eq!(sels_of(&c), vec![(11, 11)]);
    assert!(has(&c, &|c| matches!(c, C::Newline)), "{c:?}");
    // x then j moves from the selected line, landing on the next one.
    let j = sels_of(&sel(text, vec![(0, 12)], "(helix-line-down)"));
    assert!(
        (12..=23).contains(&j[0].1),
        "xj should land on line 2: {j:?}"
    );
    // d leaves select mode.
    engine.eval("(set! *helix-extend* #t)").unwrap();
    sel(text, vec![(0, 5)], "(helix-delete)");
    assert_eq!(
        engine.eval("*helix-extend*").unwrap().value.as_deref(),
        Some("#f")
    );
}

/// Opening the Helix tutorial switches the editor into Helix mode first, so
/// the selection-first keys it teaches are live (mirrors the Vim tutorial's
/// `evil-mode`). The `HelixMode` command must precede the buffer setup.
#[test]
fn helix_tutorial_switches_to_helix_mode() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let cmds = engine.eval("(help-with-helix-tutorial)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::HelixMode)),
        "help-with-helix-tutorial must enable Helix mode; got {cmds:?}"
    );
}

/// Helix `d` yanks every selection to the clipboard, deletes them
/// high-offset-first, and leaves one cursor per deletion.
#[test]
fn helix_delete_yanks_deletes_and_recollapses() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("hello world\n"),
        selections: vec![(0, 5)], // "hello"
        ..Default::default()
    });
    match engine.eval("(helix-delete)").unwrap().commands.as_slice() {
        [
            EditorCommand::ClipboardSet(text),
            EditorCommand::DeleteRegion { start, end },
            EditorCommand::SetSelections(p),
        ] => {
            assert_eq!(text, "hello");
            assert_eq!((*start, *end), (0, 5));
            assert_eq!(p, &vec![(0, 0)]);
        }
        other => panic!("unexpected command sequence: {other:?}"),
    }
}

/// The editing lib's pure helpers.
#[test]
fn editing_lib_helpers() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/editing.scm"))
        .unwrap();
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
    assert_eq!(v(r#"(car (sort-strings (list "c" "a" "b")))"#), "\"a\"");
    assert_eq!(v(r#"(capitalize-token "hELLO")"#), "\"Hello\"");
    assert_eq!(
        v(r#"(capitalize-words "foo\nbAR\tbaz qux")"#),
        "\"Foo\\nBar\\tBaz Qux\""
    );
    assert_eq!(v(r#"(string-join (list "a" "b" "c") "-")"#), "\"a-b-c\"");
    // sort-lines registered itself for M-x.
    assert_eq!(
        v(r#"(if (member "sort-lines" *interactive-commands*) "yes" "no")"#),
        "\"yes\""
    );
}

mod search_e2e {
    use super::*;

    #[test]
    fn walk_and_grep_respect_gitignore_and_config() {
        let dir = std::env::temp_dir().join(format!("macros-search-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        let d = dir.to_str().unwrap();
        std::process::Command::new("git")
            .arg("-C")
            .arg(d)
            .arg("init")
            .arg("-q")
            .output()
            .unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.join("a.rs"), "let needle = 1;\n").unwrap();
        std::fs::write(dir.join("b.txt"), "plain\n").unwrap();
        std::fs::write(dir.join("sub").join("c.rs"), "fn c() {}\n").unwrap();
        std::fs::write(dir.join("target").join("junk.rs"), "ignored\n").unwrap();
        std::fs::write(dir.join(".secret"), "hidden\n").unwrap();

        let (engine, _rx) = ScriptEngine::new();
        engine
            .eval("(define (any-ends? lst suf) (if (null? lst) #f (if (ends-with? (car lst) suf) #t (any-ends? (cdr lst) suf))))")
            .unwrap();
        let walks = |q: &str| engine.eval(q).unwrap().value.unwrap();

        // Default walk: real files in, gitignored + hidden out.
        let w = format!("(walk-files {d:?})");
        assert_eq!(walks(&format!("(any-ends? {w} \"a.rs\")")), "#t");
        assert_eq!(walks(&format!("(any-ends? {w} \"sub/c.rs\")")), "#t");
        assert_eq!(
            walks(&format!("(any-ends? {w} \"junk.rs\")")),
            "#f",
            "gitignored"
        );
        assert_eq!(
            walks(&format!("(any-ends? {w} \".secret\")")),
            "#f",
            "hidden"
        );

        // Configurable exclude.
        engine.eval(r#"(search-exclude "*.txt")"#).unwrap();
        assert_eq!(
            walks(&format!("(any-ends? {w} \"b.txt\")")),
            "#f",
            "excluded glob"
        );
        // Configurable include (whitelist) — only .rs after reset.
        engine.eval("(search-reset)").unwrap();
        engine.eval(r#"(search-include "*.rs")"#).unwrap();
        assert_eq!(
            walks(&format!("(any-ends? {w} \"b.txt\")")),
            "#f",
            "not whitelisted"
        );
        assert_eq!(walks(&format!("(any-ends? {w} \"a.rs\")")), "#t");
        // Hidden opt-in surfaces .secret.
        engine.eval("(search-reset)").unwrap();
        engine
            .eval(r#"(set-search-option "hidden" "true")"#)
            .unwrap();
        assert_eq!(walks(&format!("(any-ends? {w} \".secret\")")), "#t");

        // grep-files finds the needle and skips ignored dirs.
        engine.eval("(search-reset)").unwrap();
        let g = format!(r#"(grep-files {d:?} "needle")"#);
        assert_eq!(walks(&format!("(length {g})")), "1");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_root_prefers_outermost_vcs_root() {
        // Repo root has .git; a nested member crate has its own Cargo.toml.
        // Resolution from inside the member must return the repo root, not the
        // member dir, so workspace members don't show up as separate projects.
        let dir = std::env::temp_dir().join(format!("macros-projroot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("crates/member/src")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap(); // marker presence is enough
        std::fs::write(dir.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(dir.join("crates/member/Cargo.toml"), "[package]\n").unwrap();
        let d = dir.to_str().unwrap();

        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).expect("startup script");
        }
        let root = engine
            .eval(&format!("(project-root \"{d}/crates/member/src\")"))
            .unwrap()
            .value
            .unwrap();
        assert_eq!(root, format!("\"{d}\""), "member resolves to repo root");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Regressions for the modal-keybinding fixes: Helix vertical motion must carry
/// a CHARACTER column (a byte column lands inside a multibyte char), the vim
/// word motions must be class-aware, and the help commands must follow the
/// active modal keymap instead of assuming `fundamental`.
mod modal_keys {
    use super::*;

    /// A ScriptEngine with every startup script loaded. Returns the outcome
    /// receiver too: the caller binds it so the channel stays open for the
    /// engine's lifetime.
    fn engine_with_startup() -> (
        ScriptEngine,
        futures::channel::mpsc::UnboundedReceiver<crate::script::ScriptOutcome>,
    ) {
        let (engine, rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).expect("a startup script failed to load");
        }
        (engine, rx)
    }

    /// Helix `j`/`k` preserve the character column, so a move onto a line with
    /// multibyte text lands ON a character — never inside one. With the old
    /// byte-column arithmetic, moving down from column 2 of "abcd" onto "aébc"
    /// produced byte 7, the second byte of `é`, which the rope refuses to slice
    /// at.
    #[test]
    fn helix_vertical_motion_lands_on_char_boundaries() {
        let (engine, _rx) = engine_with_startup();
        // line 0 "abcd" = bytes 0..4; line 1 "aébc" starts at byte 5, where
        // 'a'=5, 'é'=6..8, 'b'=8, 'c'=9. Byte 7 is mid-codepoint.
        let text = "abcd\naébc\n";
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            selections: vec![(2, 2)],
            ..Default::default()
        });
        let pos = match engine
            .eval("(helix-line-down)")
            .unwrap()
            .commands
            .as_slice()
        {
            [EditorCommand::SetSelections(p)] => p[0].1,
            other => panic!("expected one SetSelections, got {other:?}"),
        };
        assert!(
            text.is_char_boundary(pos),
            "helix-line-down produced mid-codepoint byte {pos} in {text:?}"
        );
        // Column 2 of "aébc" is the 'b', at byte 8.
        assert_eq!(pos, 8);

        // And `k` at the top line stays put rather than clamping to line 0 and
        // silently resetting the column.
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            selections: vec![(2, 2)],
            ..Default::default()
        });
        match engine.eval("(helix-line-up)").unwrap().commands.as_slice() {
            [EditorCommand::SetSelections(p)] => assert_eq!(p[0], (2, 2)),
            other => panic!("expected one SetSelections, got {other:?}"),
        }
    }

    /// Vim `b` / `e` are class-aware — the mirrors of `w` — so they stop inside
    /// a punctuation run. Emacs's `backward-word` / `forward-word` skip
    /// punctuation as a separator and so disagree with `w` about where words
    /// are; that asymmetry is what these motions replace.
    #[test]
    fn vim_word_motions_are_class_aware() {
        use crate::buffer::Buffer;
        let b = Buffer::from_rope(Rope::from_str("foo.bar baz"));
        // `b` from the start of "bar" (byte 4) stops on the '.', not on "foo".
        assert_eq!(b.backward_word_start(4), 3);
        assert_eq!(b.backward_word_start(3), 0);
        // `e` from 0 lands ON the last char of "foo" (byte 2), then on the '.'.
        assert_eq!(b.forward_word_end(0), 2);
        assert_eq!(b.forward_word_end(2), 3);
        // Emacs `backward-word` is unchanged and still skips the punctuation.
        assert_eq!(b.backward_word(4), 0);
        // WORD motions treat "foo.bar" as one token.
        assert_eq!(b.forward_bigword_start(0), 8);
        assert_eq!(b.forward_bigword_end(0), 6);
        assert_eq!(b.backward_bigword_start(8), 0);
    }

    /// Character columns round-trip through the vertical-motion bridges, and a
    /// column past a short line clamps to that line's end (still on a boundary).
    #[test]
    fn char_column_bridges_round_trip() {
        use crate::buffer::Buffer;
        let b = Buffer::from_rope(Rope::from_str("aébc\nxy\n"));
        assert_eq!(b.char_column(3), 2); // byte 3 = 'b' = char column 2
        assert_eq!(b.byte_at_char_column(0, 2), 3);
        // "aébc" is bytes 0..5 (é is two bytes), so line 1 "xy" is bytes 6..8.
        // A column past its end clamps to that end — still a char boundary.
        assert_eq!(b.byte_at_char_column(1, 9), 8);
        assert_eq!(b.byte_at_char_column(1, 1), 7);
    }

    /// The help commands follow the ACTIVE modal keymap. Under evil, `j` must
    /// resolve (it is bound in `evil-normal`); with modal editing off, the same
    /// lookup falls back to `fundamental` only.
    #[test]
    fn help_follows_the_active_modal_keymap() {
        let (engine, _rx) = engine_with_startup();
        let keymaps = |evil: bool, helix: bool| {
            engine.set_snapshot(EditorSnapshot {
                evil_enabled: evil,
                helix_enabled: helix,
                ..Default::default()
            });
            engine
                .eval("(active-keymaps)")
                .unwrap()
                .value
                .unwrap_or_default()
        };
        assert!(keymaps(false, false).contains("fundamental"));
        assert!(!keymaps(false, false).contains("evil-normal"));
        assert!(keymaps(true, false).contains("evil-normal"));
        // Helix wins even though `evil-enabled?` is also true there (one shared
        // state machine, two keymap families).
        let h = keymaps(true, true);
        assert!(h.contains("helix-normal"), "got {h}");
        assert!(!h.contains("evil-normal"), "got {h}");
    }

    /// Every keymap chord is bound exactly once across all startup scripts.
    /// `define-key` is a map insert, so a second binding for the same chord
    /// silently wins by file load order and the first command becomes
    /// unreachable by key — which is how `C-c c`, `C-c C-d`, `C-c C-f` and
    /// `C-h b` each ended up with a dead binding.
    #[test]
    fn no_chord_is_silently_double_bound() {
        use std::collections::HashMap;
        // Deliberate overrides: a later package upgrades an earlier command on
        // the same chord (helm/ibuffer replacing the plain builtins, undo-tree
        // re-stating evil's C-r with the identical command).
        const ALLOWED: &[(&str, &str)] = &[
            ("fundamental", "alt-x"),
            ("fundamental", "ctrl-x b"),
            ("fundamental", "ctrl-x ctrl-b"),
            ("fundamental", "ctrl-x ctrl-f"),
            ("evil-normal", "ctrl-r"),
        ];
        let re = regex::Regex::new(r#"\(define-key\s+"([^"]+)"\s+"([^"]+)""#).unwrap();
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        for src in crate::runtime::startup_scripts() {
            for c in re.captures_iter(src) {
                *seen
                    .entry((c[1].to_string(), c[2].to_string()))
                    .or_default() += 1;
            }
        }
        let mut dupes: Vec<String> = seen
            .into_iter()
            .filter(|((km, chord), n)| *n > 1 && !ALLOWED.contains(&(km.as_str(), chord.as_str())))
            .map(|((km, chord), n)| format!("{km} {chord:?} bound {n}x"))
            .collect();
        dupes.sort();
        assert!(
            dupes.is_empty(),
            "double-bound chords:\n  {}",
            dupes.join("\n  ")
        );
    }
}

/// query-replace / replace-string (replace.scm), occur + editable results
/// (occur.scm), and the `buffer-search-all` / `regexp-search-lines` bridges.
mod search_replace_tests {
    use super::*;

    fn engine_with(text: &str, point: usize) -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        // The receiver is dropped: these tests only read eval results.
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine.set_snapshot(EditorSnapshot {
            name: "src.txt".into(),
            text: Rope::from_str(text),
            point,
            ..Default::default()
        });
        engine
    }

    fn value(engine: &ScriptEngine, q: &str) -> String {
        engine.eval(q).unwrap().value.unwrap_or_default()
    }

    fn commands(engine: &ScriptEngine, q: &str) -> Vec<EditorCommand> {
        engine.eval(q).unwrap().commands
    }

    fn replacements(cmds: &[EditorCommand]) -> Vec<(usize, usize, String)> {
        cmds.iter()
            .filter_map(|c| match c {
                EditorCommand::ReplaceRegion { start, end, text } => {
                    Some((*start, *end, text.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// Apply ReplaceRegion commands (byte offsets) to `text`, in order — what
    /// the editor does — so tests can check the resulting buffer.
    fn apply(text: &str, reps: &[(usize, usize, String)]) -> String {
        let mut s = text.to_string();
        for (a, b, t) in reps {
            s.replace_range(*a..*b, t);
        }
        s
    }

    #[test]
    fn replacement_expansion_backrefs_and_case() {
        let e = engine_with("", 0);
        assert_eq!(
            value(
                &e,
                r#"(qr-expand-replacement "<\\1|\\2|\\&|\\\\|\\9>" (list "ab" "a" "b"))"#
            ),
            r#""<a|b|ab|\\|>""#
        );
        // Multibyte groups and literal text survive the char walk.
        assert_eq!(
            value(&e, r#"(qr-expand-replacement "é\\1ü\\n" (list "x" "ö"))"#),
            "\"éöü\\n\""
        );
        // Emacs case-replace: a lower-case replacement copies the match's case.
        assert_eq!(value(&e, r#"(qr-case-adjust "bar" "FOO")"#), r#""BAR""#);
        assert_eq!(value(&e, r#"(qr-case-adjust "bar" "Foo")"#), r#""Bar""#);
        assert_eq!(value(&e, r#"(qr-case-adjust "bar" "foo")"#), r#""bar""#);
        assert_eq!(
            value(&e, r#"(qr-case-adjust "émile" "ÉCOLE")"#),
            r#""ÉMILE""#
        );
        // …but not when the user typed an upper-case replacement or FROM.
        assert_eq!(
            value(&e, r#"(qr-replacement-for (list 0 3 "FOO") "Bar" #f #t)"#),
            r#""Bar""#
        );
        assert_eq!(
            value(&e, r#"(qr-replacement-for (list 0 3 "FOO") "bar" #f #f)"#),
            r#""bar""#
        );
        // Smart case + literal quoting.
        assert_eq!(value(&e, r#"(qr-pattern "a.b" #f #t)"#), r#""(?i)a\\.b""#);
        assert_eq!(
            value(&e, r#"(qr-pattern "A.b" #t (qr-fold? "A.b"))"#),
            r#""A.b""#
        );
    }

    #[test]
    fn buffer_search_all_reports_byte_offsets_and_groups() {
        let e = engine_with("héllo wörld\nfoo bar foo\n", 0);
        assert_eq!(
            value(&e, r#"(buffer-search-all "(f)(o)o" 0 100)"#),
            r#"((14 17 "foo" "f" "o") (22 25 "foo" "f" "o"))"#
        );
        // `^` is a real line anchor even when the window starts mid-line, and
        // matches must lie wholly inside the window.
        assert_eq!(value(&e, r#"(buffer-search-all "^foo" 15 100)"#), "()");
        assert_eq!(
            value(&e, r#"(buffer-search-all "foo" 0 24)"#),
            r#"((14 17 "foo"))"#
        );
        assert!(value(&e, r#"(buffer-search-all "(" 0 10)"#).contains("unclosed group"));
        assert_eq!(
            value(&e, r#"(regexp-search-lines "o" (list "wö o" "x"))"#),
            "(((4 5)) ())"
        );
    }

    #[test]
    fn query_replace_session_over_multibyte_text() {
        let text = "héllo Foo wörld\nfoo bar FOO — foo\n";
        let e = engine_with(text, 0);
        let start = commands(&e, r#"(qr-start "foo" "bar" #f 0 (point-max) #f #f #f)"#);
        assert!(
            start
                .iter()
                .any(|c| matches!(c, EditorCommand::UndoAmalgamateBegin))
        );
        assert!(start.iter().any(
            |c| matches!(c, EditorCommand::ReadKeyStart { callback, .. } if callback == "qr-key")
        ));
        assert!(
            start
                .iter()
                .any(|c| matches!(c, EditorCommand::SetRegion { start: 7, end: 10 }))
        );
        let mut reps = Vec::new();
        reps.extend(replacements(&commands(&e, r#"(qr-key "y")"#))); // Foo -> Bar
        reps.extend(replacements(&commands(&e, r#"(qr-key "n")"#))); // skip foo
        reps.extend(replacements(&commands(&e, r#"(qr-key "!")"#))); // FOO, foo
        assert_eq!(apply(text, &reps), "héllo Bar wörld\nfoo bar BAR — bar\n");
        // The session already ended at `!`: a stray key only disarms.
        let done = commands(&e, r#"(qr-key "q")"#);
        assert!(replacements(&done).is_empty(), "{done:?}");
        assert_eq!(value(&e, "*qr-count*"), "3");
    }

    #[test]
    fn query_replace_undo_back_and_finish() {
        let text = "a1 a2 a3";
        let e = engine_with(text, 0);
        commands(
            &e,
            r#"(qr-start "a([0-9])" "<\\1>" #t 0 (point-max) #f #f #f)"#,
        );
        let mut reps = Vec::new();
        reps.extend(replacements(&commands(&e, r#"(qr-key " ")"#)));
        reps.extend(replacements(&commands(&e, r#"(qr-key "y")"#)));
        assert_eq!(apply(text, &reps), "<1> <2> a3");
        reps.extend(replacements(&commands(&e, r#"(qr-key "u")"#))); // a2 back
        assert_eq!(apply(text, &reps), "<1> a2 a3");
        reps.extend(replacements(&commands(&e, r#"(qr-key "^")"#)));
        reps.extend(replacements(&commands(&e, r#"(qr-key "U")"#)));
        assert_eq!(apply(text, &reps), text);
        reps.extend(replacements(&commands(&e, r#"(qr-key ".")"#)));
        assert_eq!(apply(text, &reps), "<1> a2 a3");
        assert_eq!(value(&e, "*qr-active?*"), "#f");
    }

    #[test]
    fn query_replace_quits_on_escape_and_stray_keys() {
        let e = engine_with("x x", 0);
        commands(&e, r#"(qr-start "x" "y" #f 0 (point-max) #f #f #f)"#);
        let cmds = commands(&e, r#"(qr-key "escape")"#);
        assert!(cmds.iter().any(|c| matches!(c, EditorCommand::ReadKeyStop)));
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::UndoAmalgamateEnd))
        );
        assert!(replacements(&cmds).is_empty());
        // A key after the session ended just disarms the capture.
        let cmds = commands(&e, r#"(qr-key "y")"#);
        assert!(replacements(&cmds).is_empty());
    }

    #[test]
    fn replace_string_from_point_and_in_region() {
        let text = "ö-ab ab ab";
        // From point (byte 6, the 2nd "ab" — after the 2-byte ö) to the end.
        let e = engine_with(text, 6);
        let cmds = commands(
            &e,
            r#"(qr-replace-all-in "ab" "ÿÿ" #f (point) (point-max))"#,
        );
        assert_eq!(apply(text, &replacements(&cmds)), "ö-ab ÿÿ ÿÿ");
        // Within a region [3, 9): only the first two.
        let cmds = commands(&e, r#"(qr-replace-all-in "a(b)" "\\1\\1" #t 3 9)"#);
        assert_eq!(apply(text, &replacements(&cmds)), "ö-bb bb ab");
    }

    #[test]
    fn occur_collects_lines_and_lays_out_byte_offsets() {
        let e = engine_with("héllo Foo wörld\nnothing\nfoo bar FOO\n", 0);
        assert_eq!(
            value(&e, r#"(occur-collect (occur-fold-pattern "foo"))"#),
            r#"(3 ("src.txt" "" 0 "      1:" "héllo Foo wörld") ("src.txt" "" 2 "      3:" "foo bar FOO"))"#
        );
        // Header "é\n" is 3 bytes; the match after a multibyte char lands on
        // byte, not char, offsets; read-only ranges cover header+prefixes.
        assert_eq!(
            value(
                &e,
                r#"(results-layout (list "é" "occur-mode" "(?i)foo"
                     (list->vector (list (results-record "b" "" 0 "1:" "é foo")
                                         (results-record "b" "" 1 "2:" "FOO")))))"#
            ),
            r#"("é\n1:é foo\n2:FOO" ((12 14 "occur-prefix") (14 17 "occur-match") (3 5 "occur-prefix") (8 11 "occur-match")) ((0 5) (12 14)))"#
        );
    }

    #[test]
    fn results_parse_edits_detects_changes_and_broken_lines() {
        let e = engine_with("", 0);
        let spec = r#"(list "hdr" "occur-mode" "foo"
            (list->vector (list (results-record "b" "" 1 "     2:" "foo é")
                                (results-record "b" "" 3 "     4:" "zz"))))"#;
        assert_eq!(
            value(
                &e,
                &format!(r#"(results-parse-edits {spec} "hdr\n     2:FOO é\n     4:zz")"#)
            ),
            r#"((0 "FOO é"))"#
        );
        assert!(
            value(
                &e,
                &format!(r#"(results-parse-edits {spec} "hdr\n     2:x\nnew\n     4:zz")"#)
            )
            .contains("number of result lines changed")
        );
        assert!(
            value(
                &e,
                &format!(r#"(results-parse-edits {spec} "hdr\n  2:x\n     4:zz")"#)
            )
            .contains("Line 2 lost its prefix")
        );
    }

    #[test]
    fn results_apply_file_patches_lines_on_disk() {
        let dir = std::env::temp_dir().join(format!("macros-wgrep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.txt");
        // Line 1 has trailing spaces + CR (grep shows it trimmed); line 2 is
        // multibyte; line 3 changed since the search and must be skipped.
        std::fs::write(&path, "keep\nfoo é  \r\nbär\nstale\n").unwrap();
        let e = engine_with("", 0);
        let p = path.to_str().unwrap();
        let res = value(
            &e,
            &format!(
                r#"(results-apply-file "{p}" (list (list 0 1 "foo é" "FOO É")
                                                  (list 1 2 "bär" "baz")
                                                  (list 2 3 "fresh" "x")))"#
            ),
        );
        assert_eq!(res, "((1 0) . 1)");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "keep\nFOO É  \r\nbaz\nstale\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn results_patch_buffer_line_uses_byte_offsets() {
        // Line 1 = "é foo  " (trailing spaces kept for a grep-trimmed view).
        let e = engine_with("ab\né foo  \nz", 0);
        let cmds = commands(&e, r#"(results-patch-buffer-line (list 0 1 "é foo" "ü"))"#);
        assert_eq!(replacements(&cmds), vec![(3, 9, "ü".to_string())]);
        // A line that no longer matches is left alone.
        let cmds = commands(&e, r#"(results-patch-buffer-line (list 0 2 "y" "q"))"#);
        assert!(replacements(&cmds).is_empty());
        // Records stay mutable so applied edits can be folded back in.
        assert_eq!(
            value(
                &e,
                r#"(begin (results-set! "*t*" "h" "occur-mode" "x" (list 1 2))
                          (vector-set! (results-records (results-spec "*t*")) 0 9)
                          (vector-ref (results-records (results-spec "*t*")) 0))"#
            ),
            "9"
        );
    }

    #[test]
    fn grep_records_use_relative_prefixes() {
        let e = engine_with("", 0);
        assert_eq!(
            value(
                &e,
                r#"(projectile-grep-record "/proj" "/proj/src/é.rs:12:  x: é")"#
            ),
            r#"("" "/proj/src/é.rs" 11 "src/é.rs:12:" "  x: é")"#
        );
    }

    #[test]
    fn replace_keys_are_bound() {
        let e = engine_with("", 0);
        let cmds = commands(&e, include_str!("../../../scheme/replace.scm"));
        let bound = |chord: &str, cmd: &str| {
            cmds.iter().any(|c| {
                matches!(c, EditorCommand::DefineKey(m, k, v)
                    if m == "fundamental" && k == chord && v == cmd)
            })
        };
        assert!(bound("alt-%", "query-replace"));
        assert!(bound("ctrl-alt-%", "query-replace-regexp"));
        assert!(bound("ctrl-c p r", "projectile-replace"));
        for cmd in [
            "query-replace",
            "query-replace-regexp",
            "replace-string",
            "replace-regexp",
            "project-query-replace",
            "projectile-replace",
            "results-edit",
        ] {
            let q = format!(r#"(if (member "{cmd}" *interactive-commands*) "y" "n")"#);
            assert_eq!(value(&e, &q), r#""y""#, "{cmd} not registered");
        }
    }

    #[test]
    fn avy_targets_respects_narrowing_and_utf8() {
        let (e, _rx) = ScriptEngine::new();
        e.eval(include_str!("../../../scheme/core.scm")).unwrap();
        e.eval(include_str!("../../../scheme/jump-avy.scm"))
            .unwrap();
        let text = "HEADER a\nTARGET café a\nFOOTER a\n";
        let start = text.find("TARGET").unwrap();
        let end = text.find("FOOTER").unwrap();
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point: start,
            narrow: Some((start, end)),
            ..Default::default()
        });
        // Only the 'a' inside "TARGET café a\n" (bytes start..end) should be returned —
        // NOT HEADER's 'a' (byte 7) and NOT FOOTER's 'a' (past point-max).
        let targets = value(&e, r#"(avy--targets "a" 0 10)"#);
        let a_in_cafe = text.find("café").unwrap() + 1;
        let a_trailing = text.find("café a").unwrap() + "café ".len();
        assert_eq!(targets, format!("({a_in_cafe} {a_trailing})"));
        let e_target = value(&e, r#"(avy--targets "é" 0 10)"#);
        assert_eq!(e_target, format!("({})", text.find('é').unwrap()));
    }

    #[test]
    fn evil_word_objects_and_search_handle_utf8_and_narrowing() {
        let (e, _rx) = ScriptEngine::new();
        e.eval(include_str!("../../../scheme/core.scm")).unwrap();
        e.eval(include_str!("../../../scheme/evil-motions.scm"))
            .unwrap();
        e.eval(include_str!("../../../scheme/evil-operators.scm"))
            .unwrap();

        let text = "café naïve 🚀 αβγ\n";
        let cafe_len = "café".len(); // 5 bytes (é is 2 bytes)
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point: 0,
            ..Default::default()
        });
        assert_eq!(
            value(&e, "(evil-object-word #t)"),
            format!("(0 . {cafe_len})")
        );
        assert_eq!(
            value(&e, "(evil-object-word #f)"),
            format!("(0 . {})", cafe_len + 1)
        );
        assert_eq!(
            value(&e, "(evil-word-at-point)"),
            format!("(0 . {cafe_len})")
        );

        // Point on the rocket emoji selects the 4-byte emoji as a single punct run,
        // and `*` skips past the emoji to find the Greek word αβγ.
        let rocket = text.find('🚀').unwrap();
        let greek = text.find("αβγ").unwrap();
        let greek_end = greek + "αβγ".len();
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point: rocket,
            ..Default::default()
        });
        assert_eq!(
            value(&e, "(evil-object-word #t)"),
            format!("({rocket} . {})", rocket + '🚀'.len_utf8())
        );
        assert_eq!(
            value(&e, "(evil-word-at-point)"),
            format!("({greek} . {greek_end})")
        );

        // `evil-object-pair` respects buffer narrowing (ignores parens before point-min).
        let nar_text = "(outer (inner))";
        let inner_start = nar_text.find("(inner)").unwrap();
        let inner_end = inner_start + "(inner)".len();
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(nar_text),
            point: inner_start + 1,
            narrow: Some((inner_start, inner_end)),
            ..Default::default()
        });
        assert_eq!(
            value(&e, r#"(evil-object-pair "(" ")" #f)"#),
            format!("({inner_start} . {inner_end})")
        );
    }

    #[test]
    fn replace_and_query_replace_refuse_read_only_buffers() {
        let (e, _rx) = ScriptEngine::new();
        e.eval(include_str!("../../../scheme/core.scm")).unwrap();
        e.eval(include_str!("../../../scheme/replace.scm")).unwrap();
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str("foo bar foo\n"),
            read_only: true,
            ..Default::default()
        });
        for expr in [
            r#"(qr-replace-all-in "foo" "BAR" #f 0 12)"#,
            r#"(qr-start "foo" "BAR" #f 0 12 #f #f #f)"#,
        ] {
            let cmds = e.eval(expr).unwrap().commands;
            assert!(
                !cmds
                    .iter()
                    .any(|c| matches!(c, EditorCommand::ReplaceRegion { .. })),
                "{expr} must not queue ReplaceRegion on a read-only buffer: {cmds:?}"
            );
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{expr} should echo 'Buffer is read-only': {cmds:?}"
            );
        }
    }

    #[test]
    fn evil_and_helix_motions_respect_narrowing_and_helix_guards_read_only() {
        let (e, _rx) = ScriptEngine::new();
        for m in ["evil", "helix"] {
            load_with_deps(&e, m);
        }

        // Evil gg / G / 1G / 99G / evil-last-line / evil-lines-range inside narrowing.
        let text = "TOP\n  mid1\n  mid2\nBOT\n";
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point: 13,
            narrow: Some((4, 18)), // "  mid1\n  mid2\n"
            ..Default::default()
        });
        assert_eq!(
            e.eval("(evil-last-line)").unwrap().value.as_deref(),
            Some("2")
        );
        assert_eq!(
            e.eval("(evil-lines-range 99)").unwrap().value.as_deref(),
            Some("(11 18 #f)")
        );
        let gg_cmds = e.eval("(evil-goto-first-line)").unwrap().commands;
        assert!(
            gg_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::GotoChar(6))),
            "gg should land on first non-blank of narrowed line 1: {gg_cmds:?}"
        );
        let g_cmds = e.eval("(evil-goto-last-line)").unwrap().commands;
        assert!(
            g_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::GotoChar(13))),
            "G should land on first non-blank of narrowed line 2: {g_cmds:?}"
        );
        let n_cmds = e.eval("(evil-goto-line-count 1)").unwrap().commands;
        assert!(
            n_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::GotoChar(6))),
            "1G should clamp to first narrowed line: {n_cmds:?}"
        );

        // Helix gg / ge / j / k stay inside narrowed region.
        let htext = "TOP\nmid1\nmid2\nBOT\n";
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(htext),
            point: 4,
            selections: vec![(4, 4)],
            narrow: Some((4, 14)), // "mid1\nmid2\n"
            ..Default::default()
        });
        assert!(
            e.eval("(helix-goto-top)")
                .unwrap()
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(4, 4)]))
        );
        assert!(
            e.eval("(helix-goto-bottom)")
                .unwrap()
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(9, 9)]))
        );
        assert!(
            e.eval("(helix-line-up)")
                .unwrap()
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(4, 4)]))
        );
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(htext),
            point: 9,
            selections: vec![(9, 9)],
            narrow: Some((4, 14)),
            ..Default::default()
        });
        assert!(
            e.eval("(helix-line-down)")
                .unwrap()
                .commands
                .iter()
                .any(|c| matches!(c, EditorCommand::SetSelections(p) if p == &[(9, 9)]))
        );

        // Helix mutating commands refuse read-only buffers cleanly.
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str("alpha beta\ngamma delta\n"),
            point: 5,
            selections: vec![(0, 5)],
            read_only: true,
            ..Default::default()
        });
        for expr in [
            "(helix-delete)",
            "(helix-change)",
            "(helix-replace-char)",
            r#"(helix-replace-dispatch "x")"#,
            "(helix-switch-case)",
            "(helix-to-lowercase)",
            "(helix-to-uppercase)",
            "(helix-join-lines)",
            "(helix-reflow)",
            "(helix-open-below)",
            "(helix-open-above)",
        ] {
            let cmds = e.eval(expr).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{expr} should echo read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::DeleteRegion { .. }
                        | EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::SetSelections(_)
                        | EditorCommand::ClipboardSet(_)
                        | EditorCommand::ReadChar { .. }
                        | EditorCommand::EvilInsertState
                        | EditorCommand::Newline
                        | EditorCommand::OpenLine
                )),
                "{expr} must not mutate, copy, prompt, or enter insert on read-only: {cmds:?}"
            );
        }
    }

    #[test]
    fn results_apply_skips_read_only_source_buffer() {
        let (e, _rx) = ScriptEngine::new();
        load_with_deps(&e, "occur");
        e.set_buffer_names(vec!["*occur*".into(), "src.txt".into()]);
        e.set_snapshot(EditorSnapshot {
            name: "*occur*".into(),
            text: Rope::from_str("1 match\n      1:café EDITED"),
            line: 1,
            ..Default::default()
        });
        e.eval(
            r#"(results-set! "*occur*" "1 match" "occur-mode" "café"
                 (list (results-record "src.txt" "" 0 "      1:" "café alpha")))"#,
        )
        .unwrap();
        let start_cmds = e.eval("(results-apply)").unwrap().commands;
        assert!(
            start_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::SwitchToBufferNamed(b) if b == "src.txt")),
            "should switch to open source buffer: {start_cmds:?}"
        );

        // Now simulate the timer callback with the read-only source buffer active.
        e.set_snapshot(EditorSnapshot {
            name: "src.txt".into(),
            text: Rope::from_str("café alpha\n"),
            read_only: true,
            ..Default::default()
        });
        let step_cmds = e.eval("(results-apply-buffer-step)").unwrap().commands;
        assert!(
            !step_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::ReplaceRegion { .. })),
            "must not queue ReplaceRegion on read-only source: {step_cmds:?}"
        );
        assert!(
            step_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::Message(m)
                    if m.contains("Applied 0 changes") && m.contains("1 skipped: buffer is read-only")
            )),
            "should report 0 applied and 1 read-only skip: {step_cmds:?}"
        );
        // The *occur* record keeps its original text (not falsely updated to "café EDITED").
        assert_eq!(
            e.eval(r#"(record-text (vector-ref (results-records (results-spec "*occur*")) 0))"#)
                .unwrap()
                .value
                .as_deref(),
            Some(r#""café alpha""#)
        );
    }

    #[test]
    fn evil_operators_respect_narrowing_and_guard_read_only_buffers() {
        let (e, _rx) = ScriptEngine::new();
        load_with_deps(&e, "evil");

        // Narrowed to "mid1\nmid2\n" (bytes 4..14): dk on first narrowed line fails,
        // while dgg / d1G / d5k from mid2 clamp to line 1 (byte 4), deleting 4..14.
        let doc = "TOP\nmid1\nmid2\nBOT\n";
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(doc),
            point: 4,
            narrow: Some((4, 14)),
            ..Default::default()
        });
        assert_eq!(
            e.eval(r#"(evil-motion "k")"#).unwrap().value.as_deref(),
            Some("#f")
        );
        assert_eq!(
            e.eval(r#"(evil-motion "-")"#).unwrap().value.as_deref(),
            Some("#f")
        );

        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(doc),
            point: 9,
            narrow: Some((4, 14)),
            ..Default::default()
        });
        for expr in [
            r#"(evil-operate "delete" 0 "" (lambda () (evil-motion "gg")))"#,
            r#"(evil-operate "delete" 1 "" (lambda () (evil-motion "G")))"#,
            r#"(evil-operate "delete" 5 "" (lambda () (evil-motion "k")))"#,
        ] {
            let cmds = e.eval(expr).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 4, end: 14 })),
                "{expr} should clamp deletion to narrowed range 4..14: {cmds:?}"
            );
        }

        // Read-only buffer: mutating Evil operators & open-line commands refuse
        // cleanly without entering Insert state, while yank still works.
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str("alpha beta\ngamma delta\n"),
            point: 2,
            read_only: true,
            ..Default::default()
        });
        for expr in [
            r#"(evil-operate "change" 0 "" (lambda () (evil-motion "w")))"#,
            r#"(evil-operate "delete" 0 "" (lambda () (evil-motion "w")))"#,
            r#"(evil-operate "downcase" 0 "" (lambda () (evil-motion "w")))"#,
            r#"(evil-operate "indent" 0 "" (lambda () (evil-motion "line")))"#,
            r#"(evil-object-cmd "change" "i" "word")"#,
            r#"(evil-object-cmd "delete" "i" "word")"#,
            "(evil-open-below)",
            "(evil-open-above)",
            "(evil-delete-line)",
        ] {
            let cmds = e.eval(expr).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{expr} should report read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::EvilInsertState
                        | EditorCommand::KillRegionBetween { .. }
                        | EditorCommand::DeleteRegion { .. }
                        | EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::Newline
                        | EditorCommand::OpenLine
                        | EditorCommand::GotoChar(_)
                )),
                "{expr} must not enter insert, mutate, or jump point on read-only: {cmds:?}"
            );
        }

        // Yank still works on read-only buffers.
        let yank_cmds = e
            .eval(r#"(evil-operate "yank" 0 "" (lambda () (evil-motion "w")))"#)
            .unwrap()
            .commands;
        assert!(
            yank_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::KillRingSave)),
            "yank should still work on read-only buffers: {yank_cmds:?}"
        );
    }

    #[test]
    fn evil_normal_x_backward_visual_case_cursor_read_only_and_collection_modes() {
        let (e, _rx) = ScriptEngine::new();
        let load_cmds: Vec<_> = crate::runtime::script_with_deps("evil")
            .into_iter()
            .flat_map(|s| e.eval(s).unwrap().commands)
            .collect();

        // `X` (shift-x) is bound in evil-normal and deletes backward by grapheme on the line.
        assert!(load_cmds.iter().any(|c| matches!(
            c,
            EditorCommand::DefineKey(km, key, cmd)
                if km == "evil-normal" && key == "shift-x" && cmd == "evil-delete-char-backward"
        )));
        let utf8 = "café🚀!\n";
        let pos_after_rocket = "café🚀".len();
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str(utf8),
            point: pos_after_rocket,
            prefix_count: 2, // 2X deletes `é🚀`
            ..Default::default()
        });
        let x_cmds = e.eval("(evil-delete-char-backward)").unwrap().commands;
        assert!(
            x_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::KillRegionBetween { start, end }
                    if *start == "caf".len() && *end == pos_after_rocket
            )),
            "2X should delete 'é🚀': {x_cmds:?}"
        );

        // Visual u / U / ~ park the cursor at the start of the folded selection.
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str("Hello World\n"),
            point: 5,
            region: Some((0, 5)),
            ..Default::default()
        });
        let vu_cmds = e.eval("(evil-visual-downcase)").unwrap().commands;
        assert!(
            vu_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::GotoChar(0))),
            "visual u should park cursor at start of selection: {vu_cmds:?}"
        );

        // Visual & normal mutating helpers refuse read-only buffers without entering Insert.
        e.set_snapshot(EditorSnapshot {
            text: Rope::from_str("Hello World\nSecond\n"),
            point: 5,
            region: Some((0, 5)),
            read_only: true,
            ..Default::default()
        });
        for expr in [
            "(evil-delete-char)",
            "(evil-delete-char-backward)",
            "(evil-delete-to-eol)",
            "(evil-change-to-eol)",
            "(evil-change-line)",
            "(evil-substitute-char)",
            "(evil-toggle-case)",
            "(evil-join-line)",
            "(evil-join-line-no-space)",
            "(evil-visual-change)",
            "(evil-visual-line-change)",
            "(evil-visual-downcase)",
            "(evil-visual-indent)",
            "(evil-visual-outdent)",
            "(evil-visual-join)",
            "(evil-visual-fill)",
            "(evil-visual-paste)",
            "(evil-visual-replace-char)",
            "(evil-block-replace-char)",
        ] {
            let cmds = e.eval(expr).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{expr} should report read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::EvilInsertState
                        | EditorCommand::KillRegion
                        | EditorCommand::KillRegionBetween { .. }
                        | EditorCommand::DeleteRegion { .. }
                        | EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::ReadChar { .. }
                )),
                "{expr} must not enter insert, mutate, or prompt on read-only: {cmds:?}"
            );
        }

        // Additional special buffers get evil-collection j/k (and plain-text modes get full motion).
        for (km, key, target) in [
            ("evil-normal:ediff-mode", "j", "next-line"),
            ("evil-normal:vundo-mode", "j", "next-line"),
            ("evil-normal:shell-output-mode", "j", "next-line"),
            (
                "evil-normal:shell-output-mode",
                "shift-g",
                "evil-goto-last-line",
            ),
            ("evil-normal:async-shell-mode", "k", "previous-line"),
            ("evil-normal:diff-mode", "shift-g", "evil-goto-last-line"),
            ("evil-normal:help-mode", "shift-g", "evil-goto-last-line"),
            ("evil-normal:skim-source-mode", "w", "forward-word-start"),
            ("evil-normal:plot-mode", "j", "next-line"),
        ] {
            assert!(
                load_cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::DefineKey(m, k, t) if m == km && k == key && t == target
                )),
                "expected {key}->{target} in {km}"
            );
        }
    }

    /// Helix mode overlays must not shadow core Helix motions (`g l` in
    /// prose-mode), must expose both `x`/`X` in grid-mode, use class-aware
    /// `backward-word-start` in welcome-mode, and bind `g e` in Helix overlays
    /// that already use `g g`.
    #[test]
    fn helix_mode_overlay_bindings() {
        let (e, _rx) = ScriptEngine::new();
        let mut load_cmds = Vec::new();
        for src in crate::runtime::startup_scripts() {
            load_cmds.extend(e.eval(src).unwrap().commands);
        }
        assert!(
            !load_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::DefineKey(m, k, _) if m == "helix-normal:prose-mode" && k == "g l"
            )),
            "helix-normal:prose-mode must not shadow Helix's core `g l` goto-line-end"
        );
        for (km, key, target) in [
            ("evil-normal:prose-mode", "g l", "prose-cycle-lens"),
            ("helix-normal:prose-mode", "g shift-l", "prose-cycle-lens"),
            ("helix-normal:grid-mode", "x", "grid-select-rows"),
            ("helix-normal:grid-mode", "shift-x", "grid-select-rows"),
            ("helix-normal:welcome-mode", "b", "backward-word-start"),
            (
                "helix-normal:feeds-search-mode",
                "g e",
                "evil-goto-last-line",
            ),
            ("helix-normal:feeds-show-mode", "g e", "evil-goto-last-line"),
            ("helix-normal:skim-mode", "g e", "evil-goto-last-line"),
            (
                "helix-normal:skim-source-mode",
                "g e",
                "evil-goto-last-line",
            ),
        ] {
            assert!(
                load_cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::DefineKey(m, k, t) if m == km && k == key && t == target
                )),
                "expected {key}->{target} in {km}"
            );
        }
    }

    /// Standard Emacs `C-x h` / `C-x u` bindings, read-only guards on Emacs
    /// editing commands, and narrowing bounds for whitespace/line commands.
    #[test]
    fn emacs_fundamental_bindings_read_only_and_narrowing() {
        let (e, _rx) = ScriptEngine::new();
        let mut load_cmds = Vec::new();
        for src in crate::runtime::startup_scripts() {
            load_cmds.extend(e.eval(src).unwrap().commands);
        }
        for (km, key, target) in [
            ("fundamental", "ctrl-x h", "mark-whole-buffer"),
            ("fundamental", "ctrl-x u", "undo"),
            ("grid-mode", "ctrl-x u", "grid-undo"),
        ] {
            assert!(
                load_cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::DefineKey(m, k, t) if m == km && k == key && t == target
                )),
                "expected {key}->{target} in {km}"
            );
        }

        // Read-only guards across Emacs Scheme editing commands.
        e.set_snapshot(EditorSnapshot {
            name: "ro.scm".into(),
            text: Rope::from_str("foo bar\n  baz\nfoobar\n"),
            point: 3,
            read_only: true,
            ..Default::default()
        });
        for expr in [
            "(join-line)",
            "(zap-to-char)",
            "(transpose-lines)",
            "(upcase-word)",
            "(downcase-word)",
            "(capitalize-word)",
            "(transpose-words)",
            "(just-one-space)",
            "(delete-blank-lines)",
            "(fill-paragraph)",
            "(comment-dwim)",
            "(transpose-sexps)",
            "(delete-horizontal-space)",
            "(kill-whole-line)",
            "(indent-rigidly)",
            "(dabbrev-expand)",
            "(insert-char)",
            "(query-replace)",
        ] {
            let cmds = e.eval(expr).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{expr} must echo read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::DeleteRegion { .. }
                        | EditorCommand::KillRegionBetween { .. }
                        | EditorCommand::GotoChar(_)
                        | EditorCommand::SetRegion { .. }
                        | EditorCommand::ReadString { .. }
                        | EditorCommand::ReadKeyStart { .. }
                        | EditorCommand::Helm { .. }
                )),
                "{expr} must not edit, move point, or prompt on read-only: {cmds:?}"
            );
        }

        // Narrowing bounds: just-one-space, delete-horizontal-space,
        // kill-whole-line, delete-trailing-whitespace, delete-duplicate-lines
        // must never emit edits outside [point-min, point-max].
        e.set_snapshot(EditorSnapshot {
            name: "nar.txt".into(),
            text: Rope::from_str("   hello   world\n"),
            point: 3,
            narrow: Some((3, 16)),
            ..Default::default()
        });
        let cmds = e.eval("(just-one-space)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { start: 3, end: 3, text } if text == " "
            )),
            "just-one-space must stop at point-min=3: {cmds:?}"
        );

        e.set_snapshot(EditorSnapshot {
            name: "nar2.txt".into(),
            text: Rope::from_str("TOP\nonly\nBOT\n"),
            point: 4,
            narrow: Some((4, 8)),
            ..Default::default()
        });
        let cmds = e.eval("(kill-whole-line)").unwrap().commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::KillRegionBetween { start: 4, end: 8 })),
            "kill-whole-line must not reach before point-min=4: {cmds:?}"
        );

        e.set_snapshot(EditorSnapshot {
            name: "nar3.txt".into(),
            text: Rope::from_str("TOP   \nmid   \nBOT   \n"),
            point: 7,
            narrow: Some((7, 14)),
            ..Default::default()
        });
        let cmds = e.eval("(delete-trailing-whitespace)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { start: 7, end: 14, text } if text == "mid\n"
            )),
            "delete-trailing-whitespace must stay within narrowing 7..14: {cmds:?}"
        );

        e.set_snapshot(EditorSnapshot {
            name: "nar4.txt".into(),
            text: Rope::from_str("dup\ndup\na\na\ndup\n"),
            point: 8,
            narrow: Some((8, 12)),
            ..Default::default()
        });
        let cmds = e.eval("(delete-duplicate-lines)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { start: 8, end: 12, text } if text == "a\n"
            )),
            "delete-duplicate-lines must stay within narrowing 8..12: {cmds:?}"
        );
    }
}
