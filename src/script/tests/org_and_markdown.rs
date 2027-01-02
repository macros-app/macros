use ropey::Rope;

use super::*;

/// Byte-offset splitting stays correct across multibyte text: string-match
/// returns BYTE offsets, so the "split at match" loops must take the head
/// with the byte-safe `byte-take` (a char-indexed substring corrupts the
/// text on any non-ASCII char before the match). Covers the shared core
/// helper plus the org consumers: TBLFM substitution, planning-line
/// repeater shifts, and noweb expansion.
#[test]
fn org_byte_safe_split_at_match() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // org.scm and its full declared dep set (core, folding, bookmarks -
    // which pulls helm/persistence/fundamental), in startup order.
    for src in crate::runtime::script_with_deps("org") {
        engine.eval(src).expect("org.scm and its deps");
    }
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // The core helper itself: é is 2 bytes, so the first 5 bytes of
    // "café!" are exactly "café"; over-length takes the whole string.
    assert_eq!(v(r#"(byte-take "café!" 5)"#), "\"café\"");
    assert_eq!(v(r#"(byte-take "abc" 99)"#), "\"abc\"");
    assert_eq!(v(r#"(byte-take "abc" 0)"#), "\"\"");

    // TBLFM field substitution with non-ASCII before the reference: the
    // prefix must survive byte-for-byte ("é→" is 5 bytes but 2 chars).
    assert_eq!(
        v(r#"(org--subst-dollar (list (list "2" "3")) 1 "é→$1*$2")"#),
        "\"é→(2)*(3)\""
    );
    assert_eq!(
        v(r#"(org--subst-at (list (list "5")) "π=@1$1")"#),
        "\"π=(5)\""
    );

    // Repeater shift on a planning line with multibyte text before the
    // stamp: the prefix is preserved and the stamp advances.
    assert_eq!(
        v(r#"(org--shift-planning "  按 SCHEDULED: <2026-06-25 Thu +1d>")"#),
        "\"  按 SCHEDULED: <2026-06-26 Fri +1d>\""
    );

    // Noweb expansion in a src block with a multibyte char before the
    // <<ref>>: the named block's body replaces the ref, prefix intact.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("#+name: blk\n#+begin_src sh\ninner\n#+end_src\n"),
        ..Default::default()
    });
    assert_eq!(
        v(r#"(org--expand-noweb "café <<blk>> done")"#),
        "\"café inner done\""
    );
}

/// Pressing C-c C-c directly on a `#+TBLFM:` line recalculates the table
/// immediately above it (standard Org-mode workflow).
#[test]
fn org_ctrl_c_ctrl_c_on_tblfm_line_recalculates_table() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    for src in crate::runtime::script_with_deps("org") {
        engine.eval(src).expect("org.scm and its deps");
    }
    let text = "| Item | Price | Qty | Total |\n\
                |------+-------+-----+-------|\n\
                | Apple | 2 | 3 | 0 |\n\
                | Pear | 5 | 4 | 0 |\n\
                #+TBLFM: $4=$2*$3\n";
    let tblfm_offset = text.find("#+TBLFM:").unwrap();
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str(text),
        point: tblfm_offset,
        ..Default::default()
    });
    let (cmds, err) = engine.eval_collecting("(org-ctrl-c-ctrl-c)");
    assert!(err.is_none(), "unexpected error: {err:?}");
    let replaced = cmds.iter().find_map(|c| match c {
        EditorCommand::ReplaceRegion { text, .. } => Some(text.as_str()),
        _ => None,
    });
    let replaced = replaced.expect("org-ctrl-c-ctrl-c on #+TBLFM: should replace table");
    assert!(replaced.contains("| 6"), "{replaced}");
    assert!(replaced.contains("| 20"), "{replaced}");
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::Message(m) if m == "Table recalculated")),
        "expected 'Table recalculated' echo, got: {cmds:?}"
    );
}

/// The Org library loads (top-level set-face/define-key/hooks all resolve)
/// and its pure parser / exporter / table helpers behave.
#[test]
fn org_lib_pure_functions() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // org.scm registers its chevron handler with the folding registry.
    // org.scm and its full declared dep set (core, folding, bookmarks -
    // which pulls helm/persistence/fundamental), in startup order.
    for src in crate::runtime::script_with_deps("org") {
        engine.eval(src).expect("org.scm and its deps");
    }
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // Heading detection + TODO cycle.
    assert_eq!(v(r#"(org--heading-level "** TODO x")"#), "2");
    assert_eq!(v(r#"(if (org--heading-level "plain line") 1 0)"#), "0");
    // C-c C-t rotates the full cycle: nothing → first keyword → … → "".
    assert_eq!(
        v(r#"(org--next-keyword #f (org--cycle-keywords))"#),
        "\"TODO\""
    );
    assert_eq!(
        v(r#"(org--next-keyword "TODO" (org--cycle-keywords))"#),
        "\"NEXT\""
    );
    assert_eq!(
        v(r#"(org--next-keyword "CANCELLED" (org--cycle-keywords))"#),
        "\"\""
    ); // last → clear
    // Custom keywords are user-defined: the built-in ships none, so a word is
    // recognized only after the user adds it to *org-custom-keywords*.
    assert_eq!(v(r#"(length *org-custom-keywords*)"#), "0");
    assert_eq!(v(r#"(if (org--custom-keyword? "BUG") 1 0)"#), "0");
    engine
        .eval(r#"(set! *org-custom-keywords* (list "BUG" "FEATURE"))"#)
        .unwrap();
    // Now recognized for fontification/parsing AND folded into the C-c C-t
    // cycle, after the TODO vocabulary: …→CANCELLED→BUG→FEATURE→"".
    assert_eq!(v(r#"(if (org--custom-keyword? "BUG") 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--custom-keyword? "TODO") 1 0)"#), "0");
    assert_eq!(
        v(r#"(org--leading-keyword "BUG crash on save")"#),
        "\"BUG\""
    );
    assert_eq!(
        v(r#"(nth (car (org-parse "* FEATURE dark mode")) 2)"#),
        "\"FEATURE\""
    );
    assert_eq!(
        v(r#"(org--next-keyword "CANCELLED" (org--cycle-keywords))"#),
        "\"BUG\""
    );
    assert_eq!(
        v(r#"(org--next-keyword "BUG" (org--cycle-keywords))"#),
        "\"FEATURE\""
    );
    assert_eq!(
        v(r#"(org--next-keyword "FEATURE" (org--cycle-keywords))"#),
        "\"\""
    ); // last → clear
    // A custom keyword has no color (inherits the title) until the user sets
    // one, then re-registers the faces.
    assert_eq!(v(r#"(if (org--keyword-color "BUG") 1 0)"#), "0");
    assert_eq!(v(r#"(org--keyword-face-name "BUG")"#), "\"org-kw-BUG\"");
    engine
        .eval(r##"(set! *org-custom-keyword-colors* (list (cons "BUG" "#ff0000")))"##)
        .unwrap();
    engine
        .eval(r#"(org--register-custom-keyword-faces)"#)
        .unwrap();
    assert_eq!(v(r#"(org--keyword-color "BUG")"#), "\"#ff0000\"");
    assert_eq!(v(r#"(if (org--keyword-color "FEATURE") 1 0)"#), "0"); // still uncolored

    // Parser: a heading + a paragraph; heading fields are extracted.
    assert_eq!(v(r#"(length (org-parse "* A\nbody text\n"))"#), "2");
    assert_eq!(
        v(r#"(car (car (org-parse "* TODO Buy milk :home:")))"#),
        "\"heading\""
    );
    assert_eq!(
        v(r#"(nth (car (org-parse "* TODO Buy milk :home:")) 2)"#),
        "\"TODO\""
    );
    assert_eq!(
        v(r#"(nth (car (org-parse "* TODO Buy milk :home:")) 4)"#),
        "\"Buy milk\""
    );
    assert_eq!(
        v(r#"(nth (car (org-parse "* TODO Buy milk :home:")) 5)"#),
        "\"home\""
    );

    // Export smoke: a heading becomes an <h1>.
    assert_eq!(
        v(r#"(if (string-contains? (org--ast->html (org-parse "* Hi")) "<h1>") 1 0)"#),
        "1"
    );

    // Table align pads each column to its widest cell.
    assert_eq!(
        v(r#"(car (org--format-table (list "| a | bb |" "| ccc | d |")))"#),
        "\"| a   | bb |\""
    );
    // Padding is by CHARS, not bytes: "é" is one display column (2 bytes),
    // so it pads to the ASCII neighbour's width instead of falling a
    // column short and skewing the pipes.
    assert_eq!(
        v(r#"(org--format-table (list "| é | b |" "| cc | d |"))"#),
        "(\"| é  | b |\" \"| cc | d |\")"
    );
    // Separator dashes track the same char widths as the data rows.
    assert_eq!(
        v(r#"(org--format-table (list "| é |" "|-|"))"#),
        "(\"| é |\" \"|---|\")"
    );

    // RET-in-table escape hatch (org.el's org-return): a plain newline at
    // end of line or in the leading indentation, table-next-row otherwise.
    assert_eq!(v(r#"(if (org--return-escapes? "| a | b |" 9) 1 0)"#), "1"); // EOL
    assert_eq!(v(r#"(if (org--return-escapes? "| a | b |" 0) 1 0)"#), "1"); // BOL
    assert_eq!(v(r#"(if (org--return-escapes? "  | a |" 1) 1 0)"#), "1"); // indent
    assert_eq!(v(r#"(if (org--return-escapes? "| a | b |" 4) 1 0)"#), "0"); // mid-cell

    // Inline-image link detection: only image-typed, undescribed links.
    assert_eq!(
        v(r#"(if (org--image-link-path "[[file:diagram.png]]") 1 0)"#),
        "1"
    );
    assert_eq!(
        v(r#"(if (org--image-link-path "[[notes.org][see]]") 1 0)"#),
        "0"
    );
    assert_eq!(v(r#"(if (org--image-link-path "plain text") 1 0)"#), "0");
    // Absolute paths pass through; relative ones resolve against the buffer dir.
    assert_eq!(
        v(r#"(org--image-link-path "[[/tmp/a.PNG]]")"#),
        "\"/tmp/a.PNG\""
    );

    // LaTeX fragment extraction: inner math of the first $…$.
    assert_eq!(
        v(r#"(org--latex-fragment "before $x^2 + 1$ after")"#),
        "\"x^2 + 1\""
    );
    assert_eq!(v(r#"(if (org--latex-fragment "no math here") 1 0)"#), "0");

    // Interactive-table helpers. Pipe byte positions and cell-at-column.
    assert_eq!(v(r#"(org--pipe-positions "| a | bb |")"#), "(0 4 9)");
    assert_eq!(v(r#"(org--cell-index-at "| a | bb |" 2)"#), "0"); // in 'a'
    assert_eq!(v(r#"(org--cell-index-at "| a | bb |" 6)"#), "1"); // in 'bb'
    assert_eq!(v(r#"(org--cell-index-at "| a | bb |" 0)"#), "0"); // before 1st pipe
    // Column count and padding to a fixed width.
    assert_eq!(v(r#"(org--table-ncols (list "| a | b |" "| c |"))"#), "2");
    assert_eq!(v(r#"(org--cells-pad "| x |" 3)"#), "(\"x\" \"\" \"\")");
    // List swap and row rebuild from cells.
    assert_eq!(
        v(r#"(org--list-swap (list "a" "b" "c") 0 2)"#),
        "(\"c\" \"b\" \"a\")"
    );
    assert_eq!(
        v(r#"(org--row-from-cells (list "a" "bb"))"#),
        "\"| a | bb |\""
    );
    // A column swap reformats and aligns: cols of "a"/"bb" become "bb"/"a".
    assert_eq!(
        v(r#"(car (org--format-table
                    (list (org--row-from-cells
                            (org--list-swap (org--cells-pad "| a | bb |" 2) 0 1)))))"#),
        "\"| bb | a |\"",
    );
    // Empty-row generator: n pipes parses back to n-1 empty cells.
    assert_eq!(v(r"(length (org--table-cells (org--pipes 4)))"), "3");
    // Byte prefix sums lengths + newlines.
    assert_eq!(v(r#"(org--rows-byte-prefix (list "ab" "cde") 1)"#), "3");

    // Three-state fold ranges. Outline: 0:* A 1:body 2:** B 3:body 4:** C 5:* D
    engine
        .eval(r"(define HS (list (list 0 1) (list 2 2) (list 4 2) (list 5 1)))")
        .unwrap();
    // A's subtree is lines 1..4; its direct children are the level-2 B and C.
    assert_eq!(v(r"(org--min-child-level HS 0 4)"), "2");
    assert_eq!(v(r"(org--direct-children HS 0 4)"), "(2 4)");
    // FOLDED hides the whole subtree (1..4).
    assert_eq!(
        v(r"(car (org--fold-ranges-for HS 6 0 (quote folded)))"),
        "(1 . 4)"
    );
    // CHILDREN hides A's own body (1..1) and each child's body; child C (line 4)
    // has none, so that degenerate range is dropped by the reapply guard.
    assert_eq!(
        v(r"(length (org--fold-ranges-for HS 6 0 (quote children)))"),
        "3"
    );
    assert_eq!(
        v(r"(car (org--fold-ranges-for HS 6 0 (quote children)))"),
        "(1 . 1)"
    );
    // A leaf heading (no body) folds to nothing.
    assert_eq!(
        v(r"(length (org--fold-ranges-for HS 6 5 (quote folded)))"),
        "0"
    );

    // Local TAB cycle. A heading with children walks subtree→folded→children→…
    assert_eq!(v(r"(org--cycle-next (quote subtree) #t)"), "folded");
    assert_eq!(v(r"(org--cycle-next (quote folded) #t)"), "children");
    assert_eq!(v(r"(org--cycle-next (quote children) #t)"), "subtree");
    // A childless heading skips the no-op 'children view: folded→subtree, so a
    // collapsed leaf expands in a single TAB (the reported two-TAB bug).
    assert_eq!(v(r"(org--cycle-next (quote folded) #f)"), "subtree");
    assert_eq!(v(r"(org--cycle-next (quote subtree) #f)"), "folded");

    // --- Drawer folding -------------------------------------------------
    // `:end:` is matched case-insensitively and distinct from an opener.
    assert_eq!(v(r#"(if (org--drawer-end-line? ":END:") 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--drawer-opener? ":tools:") 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--drawer-opener? ":end:") 1 0)"#), "0");
    // Pairing opener→`:end:` over a line list (lines 1..3 are the drawer).
    engine
        .eval(r#"(define DL (list "intro" ":tools:" "  a" "  b" ":end:" "after"))"#)
        .unwrap();
    assert_eq!(v(r"(length (org--pair-drawers DL))"), "1");
    assert_eq!(v(r"(car (org--pair-drawers DL))"), "(1 . 4)");
    // An unterminated opener (still streaming) is dropped — no fold.
    assert_eq!(
        v(r#"(length (org--pair-drawers (list ":tools:" "  a")))"#),
        "0"
    );

    // --- Layer 7: dates -------------------------------------------------
    assert_eq!(v(r"(ymd->days 1970 1 1)"), "0");
    assert_eq!(v(r"(days->ymd 0)"), "(1970 1 1)");
    assert_eq!(v(r#"(org--dow-name 0)"#), "\"Thu\"");
    assert_eq!(
        v(r#"(org--days->date-str (ymd->days 2026 6 25))"#),
        "\"2026-06-25 Thu\""
    );
    assert_eq!(v(r#"(org--read-date "+1w" 10)"#), "17");
    assert_eq!(v(r#"(org--read-date "today" 42)"#), "42");
    assert_eq!(v(r#"(org--apply-offset "+2d" 0)"#), "2");
    // Repeater shift on a "+" stamp advances from the stamp's own date.
    assert_eq!(
        v(r#"(org--shift-stamp "<2026-06-25 Thu +1d>")"#),
        "\"<2026-06-26 Fri +1d>\""
    );
    // The time of day and a warning period survive the shift.
    assert_eq!(
        v(r#"(org--shift-stamp "<2026-06-25 Thu 10:00 +1w -2d>")"#),
        "\"<2026-07-02 Thu 10:00 +1w -2d>\""
    );

    // --- Layer 7b: property drawers -------------------------------------
    assert_eq!(
        v(
            r#"(cdr (org--assoc-ci (org--drawer-props (list ":PROPERTIES:" ":ID: abc" ":END:") 0 2) "id"))"#
        ),
        "\"abc\""
    );
    assert_eq!(
        v(r#"(car (org--render-drawer (list (cons "ID" "x"))))"#),
        "\":PROPERTIES:\""
    );

    // --- Layer 7d: clock duration --------------------------------------
    assert_eq!(v(r#"(org--fmt-duration 90)"#), "\"1:30\"");
    assert_eq!(v(r#"(org--stamp-minutes "[1970-01-01 Thu 01:30]")"#), "90");

    // --- Layer 7f: capture templates -----------------------------------
    assert_eq!(
        v(r#"(org--expand-template-final "* TODO %?" "buy milk")"#),
        "\"* TODO buy milk\""
    );

    // --- Layer 7g: tag matching ----------------------------------------
    assert_eq!(v(r#"(if (org--tag-match "a+b" (list "a" "b")) 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--tag-match "a+b" (list "a")) 1 0)"#), "0");
    assert_eq!(v(r#"(if (org--tag-match "a|c" (list "c")) 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--tag-match "-x" (list "a")) 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--tag-match "-x" (list "x")) 1 0)"#), "0");

    // --- Layer 7h/6: markup export -------------------------------------
    assert_eq!(
        v(r#"(if (string-contains? (org--inline->html "+x+") "<del>") 1 0)"#),
        "1"
    );

    // --- Layer 7i: table formula evaluation ----------------------------
    assert_eq!(v(r#"(org--eval-arith "1+2*3")"#), "7");
    assert_eq!(v(r#"(org--eval-arith "(1+2)*3")"#), "9");
    assert_eq!(v(r#"(org--fmt-num (org--eval-arith "10/4"))"#), "\"2.5\"");
    assert_eq!(v(r#"(org--fmt-num (org--eval-arith "2+3"))"#), "\"5\"");
    assert_eq!(v(r#"(org--fmt-num (org--eval-arith "-3+1"))"#), "\"-2\"");
    assert_eq!(
        v(r#"(org--row-set (list "1" "2") 3 "9")"#),
        "(\"1\" \"2\" \"9\")"
    );
    assert_eq!(
        v(r#"(nth (car (org--apply-formula (list (list "1" "2" "")) "$3=$1+$2")) 2)"#),
        "\"3\""
    );

    // --- Layer 7j: export backends -------------------------------------
    assert_eq!(
        v(r##"(if (string-contains? (org--ast->md (org-parse "* Hi")) "# Hi") 1 0)"##),
        "1"
    );
    assert_eq!(v(r#"(org--inline->md "*x*")"#), "\"**x**\"");
    assert_eq!(
        v(r#"(if (string-contains? (org--ast->latex (org-parse "* Hi")) "\\section{Hi}") 1 0)"#),
        "1"
    );

    // --- Layer 7k/l: columns + list-item prefix ------------------------
    assert_eq!(
        v(r#"(cdr (car (org--parse-columns "%40ITEM %TODO")))"#),
        "\"ITEM\""
    );
    assert_eq!(
        v(r#"(car (car (org--parse-columns "%40ITEM %TODO")))"#),
        "40"
    );
    assert_eq!(v(r#"(if (org--list-line-prefix "- item") 1 0)"#), "1");
    assert_eq!(v(r#"(if (org--list-line-prefix "plain") 1 0)"#), "0");
    // `* Foo` at column 0 is a heading; an indented `*` is a bullet.
    assert_eq!(v(r#"(if (org--list-line-prefix "* Foo") 1 0)"#), "0");
    assert_eq!(v(r#"(if (org--list-line-prefix "  * item") 1 0)"#), "1");
}

/// C-c C-n / C-c C-p visibility: the hidden-interval derivation mirrors what
/// TAB actually folds (subtree state and drawers), so heading navigation
/// skips exactly the headlines that are not on screen.
#[test]
fn org_visible_heading_navigation_skips_folded() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    for src in crate::runtime::script_with_deps("org") {
        engine.eval(src).expect("org.scm and its deps");
    }
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // The Emacs chords are on the org-mode keymap.
    assert_eq!(
        v(r#"(key-binding "org-mode" "ctrl-c ctrl-n")"#),
        "\"org-next-visible-heading\""
    );
    assert_eq!(
        v(r#"(key-binding "org-mode" "ctrl-c ctrl-p")"#),
        "\"org-previous-visible-heading\""
    );
    assert_eq!(v(r#"(key-binding "fundamental" "ctrl-_")"#), "\"undo\"");

    // Buffer: h1(0) … h2(2) … h3(4) … — line indices 0-based.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("* one\nbody\n** two\ninner\n*** three\ntail\n"),
        ..Default::default()
    });
    // Nothing folded: every heading visible, all intervals empty.
    assert_eq!(v(r#"(org--hidden-intervals)"#), "()");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 4)"#), "#f");

    // Fold the level-1 subtree (line 0): its body (lines 1-6) is hidden, so
    // the child headlines at 2 and 4 are invisible.
    engine
        .eval(r#"(org--fold-state-set (list (cons 0 'folded)))"#)
        .unwrap();
    assert_eq!(v(r#"(org--hidden-intervals)"#), "((1 . 6))");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 2)"#), "#t");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 4)"#), "#t");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 0)"#), "#f");

    // `children` on the same heading hides only the grandchildren bodies —
    // the direct child's headline line (2) stays visible, its body and the
    // level-3 headline do not.
    engine
        .eval(r#"(org--fold-state-set (list (cons 0 'children) (cons 2 'subtree)))"#)
        .unwrap();
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 2)"#), "#f");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 3)"#), "#t");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 4)"#), "#t");

    // A folded drawer hides its body and :END:, but not the opener.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("* h\n:PROPERTIES:\n:x: 1\n:END:\ntail\n"),
        ..Default::default()
    });
    engine
        .eval(r#"(org--fold-state-set (list (cons 1 'folded)))"#)
        .unwrap();
    assert_eq!(v(r#"(org--hidden-intervals)"#), "((2 . 3))");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 1)"#), "#f");
    assert_eq!(v(r#"(org--line-hidden? (org--hidden-intervals) 4)"#), "#f");

    // The COMMANDS run end to end: with the level-1 subtree folded, C-c C-n
    // from the top skips the folded children to the next top-level heading —
    // and lands on a heading by queueing GotoLine (0-based). Note
    // `(buffer-line)` reads the snapshot's `line` field, not point.
    let set = |line: usize| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str("* one\nbody\n** two\ninner\n*** three\ntail\n* four\n"),
            line,
            ..Default::default()
        });
    };
    set(0);
    engine
        .eval(r#"(org--fold-state-set (list (cons 0 'folded)))"#)
        .unwrap();
    let cmds = engine.eval("(org-next-visible-heading)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoLine(6))),
        "C-c C-n from an overview should skip folded children to line 6: {cmds:?}"
    );
    // From that heading, C-c C-p walks back to the top-level heading — the
    // folded children at 2/4 are invisible.
    set(6);
    let cmds = engine
        .eval("(org-previous-visible-heading)")
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(c, EditorCommand::GotoLine(0))),
        "C-c C-p from below should return to line 0: {cmds:?}"
    );
}

/// org-roam.scm loads on top of core + org and its new pure helpers behave.
/// (Its references to org.scm functions are all in call position, so loading
/// it after org.scm resolves them.)
#[test]
fn org_roam_extended_helpers() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // org.scm and its full declared dep set (core, folding, bookmarks -
    // which pulls helm/persistence/fundamental), in startup order.
    for src in crate::runtime::script_with_deps("org") {
        engine.eval(src).expect("org.scm and its deps");
    }
    engine
        .eval(include_str!("../../../scheme/org-roam.scm"))
        .expect("org-roam.scm");
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // Slug + tag splitting.
    assert_eq!(v(r#"(org-roam--slug "Hello, World!")"#), "\"hello-world\"");
    assert_eq!(v(r#"(org-roam--split-tags ":a:b:")"#), "(\"a\" \"b\")");
    // Alias/ref value parsing: quoted tokens, else whitespace split.
    assert_eq!(
        v(r#"(org-roam--parse-quoted-list "\"alpha one\" \"beta\"")"#),
        "(\"alpha one\" \"beta\")"
    );
    assert_eq!(
        v(r#"(org-roam--parse-quoted-list "alpha beta")"#),
        "(\"alpha\" \"beta\")"
    );
    // file-meta reads :KEY: front matter and #+KEY: keywords.
    assert_eq!(
        v(r#"(org-roam--file-meta ":ROAM_REFS: https://x.test" "ROAM_REFS")"#),
        "\"https://x.test\""
    );
    // Template expansion fills ${title}/${slug}/${id}.
    assert_eq!(
        v(r#"(org-roam--expand-tmpl "${slug}.org" "My Note" "my-note" "ID1")"#),
        "\"my-note.org\""
    );
    // Daily date arithmetic (self-contained calendar).
    assert_eq!(
        v(r#"(org-roam--date-str (+ 1 (org-roam--date-str->days "2026-06-25")))"#),
        "\"2026-06-26\""
    );
    // Link-description rewrite for rename.
    assert_eq!(
        v(r#"(org-roam--rewrite-links "see [[id:ID1][Old]] end" "ID1" "New")"#),
        "\"see [[id:ID1][New]] end\""
    );
}

/// folding.scm's indentation model: which lines are fold headers and how far
/// each block extends. The snapshot-backed line readers are shadowed with a
/// pure fixture so the algorithm is exercised without a live buffer.
///
/// Fixture (indent per line, -1 = blank):
///   0 `def foo():`   header → body lines 1..2
///   1     `a`        4
///   2     `b`        4
///   3     (blank)   -1
///   4 `def bar():`   header → body line 5
///   5     `c`        4
///   6 `x`            0  not a header (nothing deeper follows)
#[test]
fn folding_indentation_model() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // Define the line readers as pure Scheme over a fixture *before* loading
    // folding.scm, so its references bind to these rather than the native
    // snapshot bridges (a live buffer would otherwise be needed).
    engine
        .eval(
            r"(define *fix* (list 0 4 4 -1 0 4 0))
              (define (line-count) (length *fix*))
              (define (line-indentation i) (nth *fix* i))",
        )
        .expect("fixture");
    engine
        .eval(include_str!("../../../scheme/folding.scm"))
        .expect("folding.scm");
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
    // Header detection.
    assert_eq!(v("(if (fold--header-indent 0 7) 1 0)"), "1");
    assert_eq!(v("(if (fold--header-indent 4 7) 1 0)"), "1");
    assert_eq!(v("(if (fold--header-indent 1 7) 1 0)"), "0"); // peer line
    assert_eq!(v("(if (fold--header-indent 3 7) 1 0)"), "0"); // blank
    assert_eq!(v("(if (fold--header-indent 6 7) 1 0)"), "0"); // nothing under
    // Block extent (inclusive last body line; trailing blank not absorbed).
    assert_eq!(v("(fold--block-end 0 0 7)"), "2");
    assert_eq!(v("(fold--block-end 4 0 7)"), "5");

    // A toggle emits the right chevron states: folding line 0 hides its body
    // (FoldLines 1..3) and flips marker 0 to closed (open=false), while the
    // untouched header 4 stays open. Toggling back reopens it.
    let fold = engine.eval("(fold-toggle-at-line 0)").unwrap().commands;
    assert!(
        fold.iter().any(|c| matches!(
            c,
            EditorCommand::SetFoldMarker {
                line: 0,
                open: false
            }
        )),
        "fold should close marker 0: {fold:?}"
    );
    assert!(fold.iter().any(|c| matches!(
        c,
        EditorCommand::SetFoldMarker {
            line: 4,
            open: true
        }
    )));
    assert!(fold.iter().any(|c| matches!(
        c,
        EditorCommand::FoldLines {
            start_line: 1,
            end_line: 3
        }
    )));
    let unfold = engine.eval("(fold-toggle-at-line 0)").unwrap().commands;
    assert!(
        unfold.iter().any(|c| matches!(
            c,
            EditorCommand::SetFoldMarker {
                line: 0,
                open: true
            }
        )),
        "unfold should reopen marker 0: {unfold:?}"
    );
    assert!(
        !unfold
            .iter()
            .any(|c| matches!(c, EditorCommand::FoldLines { .. })),
        "unfold should not re-hide anything: {unfold:?}"
    );
}

/// `set-line-image`'s optional width arg: omitted → 0 (default cap); given →
/// passed through. Exercises the core.scm wrapper over the `-impl` primitive.
#[test]
fn set_line_image_optional_width() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    assert!(matches!(
        engine.eval(r#"(set-line-image 1 "/x.png")"#).unwrap().commands.as_slice(),
        [EditorCommand::SetLineImage { line: 1, path, max_width: 0 }] if path == "/x.png"
    ));
    assert!(matches!(
        engine
            .eval(r#"(set-line-image 1 "/x.png" 800)"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::SetLineImage {
            line: 1,
            max_width: 800,
            ..
        }]
    ));
}

/// The virtual-indent primitives enqueue the right commands.
#[test]
fn set_line_indent_primitive() {
    let (engine, _rx) = ScriptEngine::new();
    assert!(matches!(
        engine
            .eval(r"(set-line-indent 3 4)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::SetLineIndent { line: 3, cols: 4 }]
    ));
    assert!(matches!(
        engine
            .eval(r"(clear-line-indents)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::ClearLineIndents]
    ));
}

/// `guard-buffer-unchanged` captures the snapshot's buffer name and edit
/// tick at call time — the editor drops the rest of the batch when either
/// no longer matches at application time (a stale debounced repaint).
#[test]
fn guard_buffer_unchanged_primitive() {
    let (engine, _rx) = ScriptEngine::new();
    engine.set_snapshot(EditorSnapshot {
        name: "notes.org".into(),
        tick: 7,
        ..Default::default()
    });
    assert!(matches!(
        engine
            .eval(r#"(guard-buffer-unchanged "org--fontify-schedule")"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::GuardBufferUnchanged { name, tick: 7, on_stale }]
            if name == "notes.org" && on_stale == "org--fontify-schedule"
    ));
}

/// `org--fontify` opens its batch with a `GuardBufferUnchanged` captured
/// BEFORE any text is read, so a repaint raced by live typing is dropped
/// whole instead of painting faces/hides/indents at stale byte offsets
/// (the "headings below the edit blink while typing" bug). The indent pass
/// shares the guard: `set-line-indent` rows follow in the same batch.
#[test]
fn org_fontify_batch_is_guarded() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // org.scm and its full declared dep set (core, folding, bookmarks -
    // which pulls helm/persistence/fundamental), in startup order.
    for src in crate::runtime::script_with_deps("org") {
        engine.eval(src).expect("org.scm and its deps");
    }
    engine.set_snapshot(EditorSnapshot {
        name: "notes.org".into(),
        tick: 3,
        text: Rope::from_str("* top\nbody\n** child\n"),
        ..Default::default()
    });
    let commands = engine.eval("(org--fontify)").unwrap().commands;
    assert!(
        matches!(
            commands.first(),
            Some(EditorCommand::GuardBufferUnchanged { name, tick: 3, on_stale })
                if name == "notes.org" && on_stale == "org--fontify-schedule"
        ),
        "the guard must be the batch's FIRST command: {commands:?}"
    );
    // Body line 1 sits one level under the level-1 heading (1 * 4 columns);
    // the level-2 heading on line 2 is indented (2-1) * 4 columns.
    for expect in [(1usize, 4usize), (2, 4)] {
        assert!(
            commands.iter().any(|c| matches!(
                c,
                EditorCommand::SetLineIndent { line, cols } if (*line, *cols) == expect
            )),
            "missing indent {expect:?}: {commands:?}"
        );
    }
    // Faces accumulate in *org--spans* and flush through the batched
    // overlay-set-faces call — the heading faces must reach the batch.
    for face in ["org-level-1", "org-level-2"] {
        assert!(
            commands.iter().any(|c| matches!(
                c,
                EditorCommand::OverlayFace { face: f, .. } if f == face
            )),
            "missing {face} overlay: {commands:?}"
        );
    }
}

/// The per-line scale primitives enqueue the right commands.
#[test]
fn set_line_scale_primitive() {
    let (engine, _rx) = ScriptEngine::new();
    assert!(matches!(
        engine
            .eval(r"(set-line-scale 2 1.6)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::SetLineScale { line: 2, scale }] if (*scale - 1.6).abs() < 1e-4
    ));
    assert!(matches!(
        engine
            .eval(r"(clear-line-scales)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::ClearLineScales]
    ));
}

/// The ghost-text primitives enqueue the right commands.
#[test]
fn ghost_text_primitives() {
    let (engine, _rx) = ScriptEngine::new();
    assert!(matches!(
        engine
            .eval(r#"(ghost-text-show "let x = 1;")"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::GhostShow { text }] if text == "let x = 1;"
    ));
    assert!(matches!(
        engine
            .eval(r"(ghost-text-clear)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::GhostClear]
    ));
    assert!(matches!(
        engine
            .eval(r"(ghost-text-accept)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::GhostAccept]
    ));
}

/// The markdown library loads and its heading detection (which drives the
/// marker-hiding and heading-scale fontify pass) is correct.
#[test]
fn markdown_lib_heading_helpers() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // markdown.scm registers its chevron handler with the folding registry.
    engine
        .eval(include_str!("../../../scheme/folding.scm"))
        .expect("folding.scm");
    engine
        .eval(include_str!("../../../scheme/markdown.scm"))
        .expect("markdown.scm");
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // ATX heading levels; a `#` with no following space is not a heading.
    assert_eq!(v("(md-heading-level \"## Title\")"), "2");
    assert_eq!(v("(md-heading-level \"#### deep\")"), "4");
    assert_eq!(v("(md-heading-level \"# Top\")"), "1");
    assert_eq!(v("(md-heading-level \"not a heading\")"), "0");
    assert_eq!(v("(md-heading-level \"#nospace\")"), "0");
    // `#` lines inside fenced code are masked (same length), not headings.
    assert_eq!(
        v("(md--mask-fences (list \"```sh\" \"# c\" \"```\" \"# H\"))"),
        "(\"```sh\" \"  c\" \"```\" \"# H\")"
    );

    // Scale tapers from h1 down, and every heading is larger than body text.
    assert_eq!(v("(> (md--heading-scale 1) (md--heading-scale 2))"), "#t");
    assert_eq!(v("(> (md--heading-scale 4) 1)"), "#t");

    // The structure signature (which gates re-fontify, fixing the per-key
    // blink) is stable when only title text changes, but differs when a
    // heading's level changes — so editing a title skips the repaint.
    assert_eq!(
        v("(equal? (md--heading-signature (list \"# A\" \"body\")) \
                   (md--heading-signature (list \"# Z\" \"text\")))"),
        "#t"
    );
    assert_eq!(
        v("(equal? (md--heading-signature (list \"# A\")) \
                   (md--heading-signature (list \"## A\")))"),
        "#f"
    );
    // Inserting a (non-heading) line — pressing Enter — leaves the signature
    // unchanged, so no repaint fires and the headers don't blink.
    assert_eq!(
        v("(equal? (md--heading-signature (list \"# A\" \"body\")) \
                   (md--heading-signature (list \"# A\" \"\" \"body\")))"),
        "#t"
    );

    // Section extent + folding. Lines: 0 "# A", 1 body, 2 body, 3 "# B", 4 body.
    // A's body is the half-open [1, 3); folding it must hide BOTH body lines
    // (this guards the off-by-one that used to leave the last body line shown).
    engine
        .eval("(define L (list \"# A\" \"b1\" \"b2\" \"# B\" \"b3\"))")
        .unwrap();
    assert_eq!(v("(md--section-body-end L 0)"), "3");
    assert_eq!(v("(md--section-body-end L 3)"), "5"); // last section runs to EOF
    // Foldable headings are those with a body (both here have one).
    assert_eq!(v("(length (md--foldable-headings L))"), "2");
    assert_eq!(v("(car (md--foldable-headings L))"), "0");
    // Folding section A must hide its whole body [1,3) — not [1,2).
    engine.eval("(md--folded-set (list 0))").unwrap();
    let cmds = engine.eval("(md--reapply-folds L)").unwrap().commands;
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::FoldLines {
                start_line: 1,
                end_line: 3
            }
        )),
        "section A should fold [1,3): {cmds:?}"
    );
}

/// The org-roam library loads and its pure helpers + the new id/time
/// primitives behave.
#[test]
fn org_roam_lib_pure_functions() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    engine
        .eval(include_str!("../../../scheme/org-roam.scm"))
        .expect("org-roam.scm");
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();

    // The two new Rust primitives.
    assert_eq!(v(r"(string-length (org-id-new))"), "36"); // v4 UUID
    assert_eq!(v(r#"(string-length (current-time "%Y%m%d%H%M%S"))"#), "14");
    assert_eq!(v(r#"(string-length (current-time "%Y-%m-%d"))"#), "10");

    // Slugify: lowercase, collapse non-alphanumerics, trim.
    assert_eq!(v(r#"(org-roam--slug "Hello, World!")"#), "\"hello-world\"");
    assert_eq!(v(r#"(org-roam--slug "  ??? ")"#), "\"untitled\"");

    // filetags parsing and grep-hit parsing.
    assert_eq!(
        v(r#"(string-join (org-roam--split-tags ":work:urgent:") "|")"#),
        "\"work|urgent\""
    );
    assert_eq!(
        v(r#"(nth (org-roam--parse-hit "/n/a.org:12:see [[id:x]]") 1)"#),
        "12"
    );
    assert_eq!(
        v(r#"(nth (org-roam--parse-hit "/n/a.org:12:see [[id:x]]") 0)"#),
        "\"/n/a.org\""
    );

    // Node lookups over a hand-built index (5-element records: …line).
    engine
        .eval(
            r#"(set! *org-roam-nodes* (list (list "ID1" "Alpha" "/n/a.org" '() 0)
                                              (list "ID2" "Beta" "/n/b.org" '() 7)))"#,
        )
        .unwrap();
    assert_eq!(v(r#"(nth (org-roam--node-by-title "Beta") 0)"#), "\"ID2\"");
    assert_eq!(v(r#"(nth (org-roam--node-by-id "ID1") 1)"#), "\"Alpha\"");
    assert_eq!(
        v(r#"(string-join (org-roam--titles) "|")"#),
        "\"Alpha|Beta\""
    );
    // Subtree node carries its headline line; file-level node is line 0.
    assert_eq!(
        v(r#"(org-roam--node-line (org-roam--node-by-id "ID2"))"#),
        "7"
    );

    // Subtree parsing: headline title cleaned, drawer :ID: found below it.
    assert_eq!(
        v(r#"(org-roam--heading-text "** TODO My Topic :tag:")"#),
        "\"TODO My Topic\""
    );
    assert_eq!(
        v(r#"(org-roam--drawer-id (list ":PROPERTIES:" ":ID:  abc-123" ":END:"))"#),
        "\"abc-123\""
    );
    assert_eq!(
        v(r#"(if (org-roam--drawer-id (list "plain text")) 1 0)"#),
        "0"
    );

    // Link-id extraction (drives graph edges).
    assert_eq!(
        v(r#"(string-join (org-roam--link-ids "see [[id:AA][x]] and [[id:BB]]") "|")"#),
        "\"AA|BB\""
    );
    // DOT label sanitising: embedded quotes become apostrophes.
    assert_eq!(v(r#"(org-roam--dot-escape "a\"b")"#), "\"a'b\"");
}

/// Regression tests for the Scheme audit fixes (markdown / editing / org /
/// org-roam / folding / persistence / themes).
mod scheme_audit_fixes {
    use super::*;

    fn engine_at(name: &str, path: &str, text: &str, point: usize, line: usize) -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        set_text(&engine, name, path, text, point, line);
        engine
    }

    fn set_text(
        engine: &ScriptEngine,
        name: &str,
        path: &str,
        text: &str,
        point: usize,
        line: usize,
    ) {
        engine.set_snapshot(EditorSnapshot {
            name: name.into(),
            path: path.into(),
            text: Rope::from_str(text),
            point,
            line,
            selections: vec![(point, point)],
            ..Default::default()
        });
    }

    fn v(engine: &ScriptEngine, q: &str) -> String {
        engine.eval(q).unwrap().value.unwrap()
    }

    #[test]
    fn md_wrap_region_lands_between_delimiters() {
        let e = engine_at("a.md", "/tmp/a.md", "abc", 1, 0);
        let cmds = e.eval(r#"(md-wrap-region "**" "**")"#).unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(3))),
            "{cmds:?}"
        );
    }

    #[test]
    fn sort_lines_keeps_trailing_newline() {
        let e = engine_at("a.txt", "", "", 0, 0);
        assert_eq!(v(&e, r#"(sort-lines-text "b\na\n")"#), r#""a\nb\n""#);
        assert_eq!(v(&e, r#"(sort-lines-text "b\na")"#), r#""a\nb""#);
    }

    #[test]
    fn org_export_inline_protects_links_and_dollar_groups() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        assert_eq!(
            v(&e, r#"(org--inline->md "/it/ [[https://a.com/b/c][d]]")"#),
            r#""_it_ [d](https://a.com/b/c)""#
        );
        let html = v(&e, r#"(org--inline->html "[[https://a.com/b/c]] *b* /i/")"#);
        assert!(html.contains(r#"href=\"https://a.com/b/c\""#), "{html}");
        assert!(html.contains("<strong>b</strong>"), "{html}");
        assert!(html.contains("<em>i</em>"), "{html}");
        let ascii = v(&e, r#"(org--inline->ascii "[[https://a.com/x/y][d]] /i/")"#);
        assert_eq!(ascii, r#""d (https://a.com/x/y) i""#);

        // Bare URLs, code/verbatim spans, and intra-word markers stay intact
        // across all 4 export backends (HTML, Markdown, LaTeX, ASCII).
        let src = r#"See https://example.com/bare?a=1&b=2. Path ~/usr/local/bin~ and =a_b_c= and foo_bar_baz and a/b/c and *one* *two*."#;
        let html2 = v(&e, &format!(r#"(org--inline->html {src:?})"#));
        assert!(
            html2.contains("https://example.com/bare?a=1&amp;b=2."),
            "HTML mangled bare URL: {html2}"
        );
        assert!(
            html2.contains("<code>/usr/local/bin</code>"),
            "HTML mangled code span: {html2}"
        );
        assert!(
            html2.contains("<code>a_b_c</code>"),
            "HTML mangled verbatim span: {html2}"
        );
        assert!(
            html2.contains("foo_bar_baz") && html2.contains("a/b/c"),
            "HTML falsely emphasized intra-word chars: {html2}"
        );
        assert!(
            html2.contains("<strong>one</strong> <strong>two</strong>."),
            "HTML missed adjacent bold spans: {html2}"
        );

        let md2 = v(&e, &format!(r#"(org--inline->md {src:?})"#));
        assert!(
            md2.contains("https://example.com/bare?a=1&b=2."),
            "MD mangled bare URL: {md2}"
        );
        assert!(
            md2.contains("`/usr/local/bin`") && md2.contains("`a_b_c`"),
            "MD mangled code spans: {md2}"
        );
        assert!(
            md2.contains("foo_bar_baz") && md2.contains("a/b/c"),
            "MD falsely emphasized intra-word chars: {md2}"
        );
        assert!(
            md2.contains("**one** **two**."),
            "MD missed adjacent bold spans: {md2}"
        );

        let tex2 = v(&e, &format!(r#"(org--inline->latex {src:?})"#));
        assert!(
            tex2.contains(r#"\\url{https://example.com/bare?a=1&b=2}."#),
            "LaTeX mangled bare URL: {tex2}"
        );
        assert!(
            tex2.contains(r#"\\texttt{/usr/local/bin}"#),
            "LaTeX mangled code span: {tex2}"
        );
        assert!(
            tex2.contains(r#"\\textbf{one} \\textbf{two}."#),
            "LaTeX missed adjacent bold spans: {tex2}"
        );

        let asc2 = v(&e, &format!(r#"(org--inline->ascii {src:?})"#));
        assert!(
            asc2.contains("https://example.com/bare?a=1&b=2."),
            "ASCII mangled bare URL: {asc2}"
        );
        assert!(
            asc2.contains("/usr/local/bin") && asc2.contains("a/b/c"),
            "ASCII dropped slashes: {asc2}"
        );

        // ASCII heading underline uses display width for wide emoji/CJK.
        let asc_h = v(&e, r#"(org--ast->ascii (org-parse "* 🚀 Hi\n"))"#);
        // "🚀 Hi" has display width 2 + 1 + 2 = 5 -> "=====".
        assert!(
            asc_h.contains("🚀 Hi\\n=====\\n"),
            "ASCII heading underline used char count instead of display width: {asc_h}"
        );
    }

    #[test]
    fn user_text_replacements_keep_dollars() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        assert_eq!(
            v(&e, r#"(org--expand-template-final "* %?" "cost $5 ${x}")"#),
            r#""* cost $5 ${x}""#
        );
        assert_eq!(
            v(
                &e,
                r##"(org-roam--expand-tmpl "#+title: ${title}" "A $1 b" "s" "i")"##
            ),
            r##""#+title: A $1 b""##
        );
        assert_eq!(
            v(
                &e,
                r#"(org-roam--rewrite-links "[[id:abc][old]]" "abc" "New $2")"#
            ),
            r#""[[id:abc][New $2]]""#
        );
    }

    #[test]
    fn org_heading_title_strips_bare_keyword() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        assert_eq!(v(&e, r#"(nth (org--parse-headline "* TODO") 3)"#), r#""""#);
        assert_eq!(
            v(&e, r#"(nth (org--parse-headline "* TODO [#A]") 3)"#),
            r#""""#
        );
        assert_eq!(
            v(&e, r#"(nth (org--parse-headline "* TODO x") 3)"#),
            r#""x""#
        );
    }

    #[test]
    fn org_move_subtree_down_needs_a_true_sibling() {
        // "** B" is followed only by its parent's sibling "* C": no move.
        let e = engine_at("a.org", "/tmp/a.org", "* A\n** B\n* C\n", 4, 1);
        let cmds = e.eval("(org-move-subtree-down)").unwrap().commands;
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::ReplaceRegion { .. })),
            "{cmds:?}"
        );
    }

    #[test]
    fn uniquified_buffers_detected_by_file_path() {
        let e = engine_at("notes.org<x>", "/tmp/x/notes.org", "* A\n", 0, 0);
        assert_eq!(v(&e, "(if (org--active?) 1 0)"), "1");
        assert_eq!(v(&e, "(org--current-file-path)"), r#""/tmp/x/notes.org""#);
        assert_eq!(v(&e, r#"(org--output-path ".md")"#), r#""/tmp/x/notes.md""#);
        set_text(&e, "README.md<y>", "/tmp/y/README.md", "# A\n", 0, 0);
        assert_eq!(v(&e, "(if (md--active?) 1 0)"), "1");
    }

    #[test]
    fn saveplace_keys_on_file_path() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let e = engine_at("Cargo.toml<m>", path, "0123456789", 5, 0);
        e.eval("(saveplace-remember)").unwrap();
        assert_eq!(v(&e, &format!("(alist-ref *saveplace* {path:?})")), "5");
    }

    #[test]
    fn org_column_formula_skips_header_rows() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        assert_eq!(
            v(
                &e,
                r#"(org--table-first-data-row (list "| a | b |" "|---+---|" "| 1 | 2 |"))"#
            ),
            "2"
        );
        assert_eq!(
            v(&e, r#"(org--table-first-data-row (list "| 1 | 2 |"))"#),
            "1"
        );
        let g =
            r#"(org--apply-formula-from (list (list "a" "b" "c") (list "1" "2" "")) "$3=$1+$2" 2)"#;
        assert_eq!(v(&e, &format!("(nth (car {g}) 2)")), r#""c""#);
        assert_eq!(v(&e, &format!("(nth (cadr {g}) 2)")), r#""3""#);
    }

    #[test]
    fn org_keywords_may_hold_hyphens_and_digits() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        e.eval(r#"(set! *org-custom-keywords* (list "IN-PROGRESS" "P1"))"#)
            .unwrap();
        assert_eq!(
            v(
                &e,
                r#"(org--parse-headline "* IN-PROGRESS [#B] Ship it :t:")"#
            ),
            r#"("*" "IN-PROGRESS" "B" "Ship it" "t")"#
        );
        assert_eq!(v(&e, r#"(org--leading-keyword "P1 later")"#), r#""P1""#);
        // An unknown hyphenated word stays part of the title.
        assert_eq!(
            v(&e, r#"(nth (org--parse-headline "* NOT-ONE x") 3)"#),
            r#""NOT-ONE x""#
        );
    }

    #[test]
    fn org_line_edits_keep_point() {
        // Point on the `l` of "Child" (byte 6): C-c C-t inserts "TODO " before
        // it, and point follows the letter instead of jumping to the line end.
        let e = engine_at("a.org", "/tmp/a.org", "** Child two\n", 6, 0);
        let cmds = e.eval("(org-todo)").unwrap().commands;
        assert!(
            matches!(cmds.last(), Some(EditorCommand::GotoChar(11))),
            "{cmds:?}"
        );
        // A planning line inserted below the heading leaves point on it.
        let e = engine_at("a.org", "/tmp/a.org", "* TODO x\nbody\n", 3, 0);
        let cmds = e
            .eval(r#"(org--plan-apply 0 "SCHEDULED" "2026-01-05")"#)
            .unwrap()
            .commands;
        assert!(
            cmds.iter().any(|c| matches!(c, EditorCommand::GotoChar(3))),
            "{cmds:?}"
        );
        // The mapping itself: before / after / at an insertion / multi-line.
        assert_eq!(
            v(&e, r#"(org--point-after-edit 2 5 8 "abc" "abcdef")"#),
            "2"
        );
        assert_eq!(
            v(&e, r#"(org--point-after-edit 9 5 8 "abc" "abcdef")"#),
            "12"
        );
        assert_eq!(v(&e, r#"(org--point-after-edit 5 5 5 "" "xyz")"#), "5");
        // Row 1, column 2 of a re-aligned table stays at row 1, column 2.
        assert_eq!(
            v(
                &e,
                r#"(org--point-after-edit 8 0 11 "| a |\n| b |" "| aa |\n| bb |")"#
            ),
            "9"
        );
    }

    #[test]
    fn org_footnote_reference_stays_at_point() {
        let e = engine_at("a.org", "/tmp/a.org", "see\n", 3, 0);
        let cmds = e.eval("(org-footnote-new)").unwrap().commands;
        let insert = cmds
            .iter()
            .position(|c| matches!(c, EditorCommand::Insert(t) if t == "[fn:1]"));
        let def = cmds.iter().position(
            |c| matches!(c, EditorCommand::InsertAt { pos: 10, text } if text == "\n[fn:1] "),
        );
        assert!(
            matches!((insert, def), (Some(i), Some(d)) if i < d),
            "{cmds:?}"
        );
    }

    #[test]
    fn org_inline_babel_replaces_previous_result() {
        let line = "src_scheme{(+ 1 2)} {{{results(old)}}} x\n";
        let e = engine_at("a.org", "/tmp/a.org", line, 0, 0);
        let cmds = e.eval("(org-babel-execute-inline)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(c,
                EditorCommand::ReplaceRegion { start: 19, end: 38, text }
                    if text == " {{{results(3)}}}")),
            "{cmds:?}"
        );
    }

    #[test]
    fn org_babel_accepts_uppercase_language_names() {
        let text = "#+BEGIN_SRC SCHEME\n(+ 3 4)\n#+END_SRC\n";
        let e = engine_at("a.org", "/tmp/a.org", text, 19, 1);
        let cmds = e.eval("(org-babel-execute)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(c,
                EditorCommand::ReplaceRegion { text, .. }
                    if text.contains("#+RESULTS:\n: 7"))),
            "{cmds:?}"
        );

        let inline = "src_SCHEME{(+ 10 5)}\n";
        let e2 = engine_at("a.org", "/tmp/a.org", inline, 0, 0);
        let cmds2 = e2.eval("(org-babel-execute-inline)").unwrap().commands;
        assert!(
            cmds2.iter().any(|c| matches!(c,
                EditorCommand::ReplaceRegion { text, .. }
                    if text == " {{{results(15)}}}")),
            "{cmds2:?}"
        );
    }

    #[test]
    fn org_agenda_scan_and_tag_match() {
        let text =
            "* Notes :ref:\n* TODO t\n  DEADLINE: <2026-01-02 Fri> SCHEDULED: <2026-01-01 Thu>\n";
        let e = engine_at("a.org", "/tmp/a.org", text, 0, 0);
        // The agenda lists both dates of `t`; a plain note is not an entry.
        assert_eq!(v(&e, r#"(length (org--scan-file "/tmp/a.org"))"#), "2");
        assert_eq!(
            v(
                &e,
                r#"(map (lambda (x) (nth x 3)) (org--scan-file "/tmp/a.org"))"#
            ),
            r#"("SCHEDULED" "DEADLINE")"#
        );
        // The tags view sees every heading once, the tagged note included.
        assert_eq!(v(&e, r#"(length (org--scan-file "/tmp/a.org" #t))"#), "2");
        assert_eq!(
            v(&e, r#"(nth (car (org--scan-file "/tmp/a.org" #t)) 6)"#),
            r#"("ref")"#
        );
        // "-" separates terms like "+" does: work AND NOT done.
        assert_eq!(
            v(&e, r#"(if (org--tag-match "work-done" (list "work")) 1 0)"#),
            "1"
        );
        assert_eq!(
            v(
                &e,
                r#"(if (org--tag-match "work-done" (list "work" "done")) 1 0)"#
            ),
            "0"
        );
        assert_eq!(
            v(&e, r#"(key-binding "evil-normal:org-agenda-mode" "j")"#),
            r#""next-line""#
        );
    }

    #[test]
    fn org_archive_and_capture_placement() {
        // ARCHIVE_TIME goes after the planning line, into an existing drawer.
        assert_eq!(
            v(
                &engine_at("a.org", "/tmp/a.org", "", 0, 0),
                r#"(org--block-add-property (list "* A" "  SCHEDULED: <x>" "body") ":K: v")"#
            ),
            r#"("* A" "  SCHEDULED: <x>" "  :PROPERTIES:" "  :K: v" "  :END:" "body")"#
        );
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        assert_eq!(
            v(
                &e,
                r#"(org--block-add-property (list "* A" ":PROPERTIES:" ":ID: 1" ":END:" "b") ":K: v")"#
            ),
            r#"("* A" ":PROPERTIES:" ":ID: 1" "  :K: v" ":END:" "b")"#
        );
        // A capture filed under a level-2 heading becomes its child.
        assert_eq!(
            v(&e, r#"(org--as-child-lines "* x\nnote" 2)"#),
            r#"("*** x" "note")"#
        );
        // %T carries the time of day, %t only the date.
        assert_eq!(
            v(
                &e,
                r#"(if (>= (string-match "^<[0-9-]+ [A-Za-z]+ [0-9]{2}:[0-9]{2}>$" (org--expand-template "%T")) 0) 1 0)"#
            ),
            "1"
        );
    }

    #[test]
    fn org_export_skips_metadata() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        assert_eq!(
            v(
                &e,
                r#"(org-parse "* H\n  SCHEDULED: <2026-01-01 Thu>\n  :PROPERTIES:\n  :ID: x\n  :END:\nbody\n: out")"#
            ),
            r#"(("heading" 1 "" "" "H" "") ("para" "body") ("example" "out"))"#
        );
        // LaTeX escapes link text but not the URL's `_`.
        assert_eq!(
            v(&e, r#"(org--inline->latex "[[http://x.com/a_b][l_k]]")"#),
            r#""\\href{http://x.com/a_b}{l\\_k}""#
        );
        // M-RET on a checkbox item starts an unchecked one.
        let e = engine_at("a.org", "/tmp/a.org", "- [X] a\n", 0, 0);
        let cmds = e.eval("(org-insert-item)").unwrap().commands;
        assert!(
            cmds.iter().any(|c| matches!(c,
                EditorCommand::InsertAt { pos: 7, text } if text == "\n- [ ] ")),
            "{cmds:?}"
        );
    }

    #[test]
    fn fold_state_follows_edits() {
        let e = engine_at("a.org", "/tmp/a.org", "* A\nbody\n* B\nbody\n", 0, 0);
        assert_eq!(
            v(
                &e,
                r#"(fold-anchor-locate (list "x" "* A" "y") (cons 0 "* A"))"#
            ),
            "1"
        );
        assert_eq!(
            v(
                &e,
                r#"(if (fold-anchor-locate (list "x") (cons 0 "* A")) 1 0)"#
            ),
            "0"
        );
        // Fold "* B" (line 2), then insert a line above it: the state follows.
        e.eval("(org--set-heading-state 2 'folded)").unwrap();
        set_text(
            &e,
            "a.org",
            "/tmp/a.org",
            "new\n* A\nbody\n* B\nbody\n",
            0,
            0,
        );
        e.eval("(org--fold-state-resync)").unwrap();
        assert_eq!(v(&e, "(car (car (org--fold-state-get)))"), "3");
        // Markdown: same relocation.
        set_text(&e, "a.md", "/tmp/a.md", "# A\nb\n# B\nb\n", 0, 0);
        e.eval("(md--folded-set (list 2))").unwrap();
        set_text(&e, "a.md", "/tmp/a.md", "x\n# A\nb\n# B\nb\n", 0, 0);
        e.eval("(md--folded-resync (md-lines))").unwrap();
        assert_eq!(v(&e, "(car (md--folded-get))"), "3");
        // Generic indentation folding: same relocation.
        set_text(&e, "a.py", "/tmp/a.py", "def f():\n  x\n", 0, 0);
        e.eval("(fold--folded-set (list 0))").unwrap();
        set_text(&e, "a.py", "/tmp/a.py", "import y\ndef f():\n  x\n", 0, 0);
        e.eval("(fold--resync)").unwrap();
        assert_eq!(v(&e, "(car (fold--folded-get))"), "1");
    }

    #[test]
    fn org_roam_commands_callable_without_args() {
        let e = engine_at("*scratch*", "", "", 0, 0);
        e.eval("(org-roam-set-directory)").unwrap();
        assert_eq!(
            v(&e, r#"(key-binding "org-roam-backlinks-mode" "g")"#),
            r#""org-roam-backlinks-refresh""#
        );
    }

    #[test]
    fn themes_define_module_faces() {
        for theme in ["macros-dark", "macros-light"] {
            let e = engine_at("a", "", "", 0, 0);
            let cmds = e
                .eval(&crate::runtime::theme_script(theme).unwrap())
                .unwrap()
                .commands;
            for face in [
                "org-level-1",
                "org-todo",
                "org-link",
                "tabulated-header",
                "projectile-modeline",
            ] {
                assert!(
                    cmds.iter()
                        .any(|c| matches!(c, EditorCommand::SetFace(f, _) if f == face)),
                    "{theme} missing {face}"
                );
            }
        }
    }

    #[test]
    fn org_table_vector_aggregates_recalculate() {
        let text = "| Item  | Cost |\n\
                    |-------+------|\n\
                    | Apple |   10 |\n\
                    | Pear  |   25 |\n\
                    |-------+------|\n\
                    | Total |    0 |\n\
                    #+TBLFM: @4$2=vsum(@2$2..@3$2)\n";
        let tblfm = text.find("#+TBLFM:").unwrap();
        let e = engine_at("calc.org", "/tmp/calc.org", text, tblfm, 6);
        let cmds = e.eval("(org-ctrl-c-ctrl-c)").unwrap().commands;
        let replaced = cmds.iter().find_map(|c| match c {
            EditorCommand::ReplaceRegion { text, .. } => Some(text.as_str()),
            _ => None,
        });
        assert!(
            replaced.is_some_and(|t| t.contains("| Total | 35")),
            "expected vsum(@2$2..@3$2) = 35, got {replaced:?}"
        );

        // Also cover vsum(@I..@II), vmean, vmin, vmax, and horizontal $C1..$C2 ranges.
        let hline_text = "| Item  | Cost |\n\
                          |-------+------|\n\
                          | Apple |   10 |\n\
                          | Pear  |   25 |\n\
                          |-------+------|\n\
                          | Total |    0 |\n\
                          #+TBLFM: @4$2=vsum(@I..@II)\n";
        set_text(
            &e,
            "calc.org",
            "/tmp/calc.org",
            hline_text,
            hline_text.find("#+TBLFM:").unwrap(),
            6,
        );
        let cmds = e.eval("(org-ctrl-c-ctrl-c)").unwrap().commands;
        let replaced = cmds.iter().find_map(|c| match c {
            EditorCommand::ReplaceRegion { text, .. } => Some(text.as_str()),
            _ => None,
        });
        assert!(
            replaced.is_some_and(|t| t.contains("| Total | 35")),
            "expected vsum(@I..@II) = 35, got {replaced:?}"
        );

        let g =
            r#"(list (list "Item" "A" "B" "Out") (list "x" "10" "20" "") (list "y" "30" "40" ""))"#;
        assert_eq!(
            v(
                &e,
                &format!(r#"(nth (cadr (org--apply-formula-from {g} "$4=vsum($2..$3)" 2)) 3)"#)
            ),
            r#""30""#
        );
        assert_eq!(
            v(
                &e,
                &format!(
                    r#"(nth (nth (org--apply-formula-from {g} "@3$4=vmean(@2$2..@3$3)" 2) 2) 3)"#
                )
            ),
            r#""25""#
        );
        assert_eq!(
            v(
                &e,
                &format!(
                    r#"(nth (nth (org--apply-formula-from {g} "@3$4=vmin(@2$2..@3$3)" 2) 2) 3)"#
                )
            ),
            r#""10""#
        );
        assert_eq!(
            v(
                &e,
                &format!(
                    r#"(nth (nth (org--apply-formula-from {g} "@3$4=vmax(@2$2..@3$3)" 2) 2) 3)"#
                )
            ),
            r#""40""#
        );
    }

    #[test]
    fn org_agenda_redo_preserves_root_and_expands_directory_entries() {
        let dir = std::env::temp_dir().join(format!(
            "macros_org_agenda_redo_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let org_path = dir.join("todo.org");
        std::fs::write(
            &org_path,
            "* TODO Ship agenda fix\n  SCHEDULED: <2026-06-01 Mon>\n",
        )
        .unwrap();
        let dir_str = dir.to_string_lossy().to_string();
        let org_str = org_path.to_string_lossy().to_string();

        // Open *Org Agenda* from the .org buffer so *org--agenda-root* is captured.
        let e = engine_at("todo.org", &org_str, "* TODO Ship agenda fix\n", 0, 0);
        e.set_snapshot(EditorSnapshot {
            name: "todo.org".into(),
            path: org_str.clone(),
            directory: dir_str.clone(),
            text: Rope::from_str("* TODO Ship agenda fix\n"),
            ..Default::default()
        });
        let initial = e.eval("(org-todo-list)").unwrap().commands;
        let has_item = |cmds: &[EditorCommand]| {
            cmds.iter().any(|c| match c {
                EditorCommand::RenderBuffer { text, .. } => text.contains("Ship agenda fix"),
                _ => false,
            })
        };
        assert!(
            has_item(&initial),
            "initial agenda missing item: {initial:?}"
        );

        // Switch to *Org Agenda* (no visited file or directory) and press `g` (redo).
        e.set_snapshot(EditorSnapshot {
            name: "*Org Agenda*".into(),
            path: String::new(),
            directory: String::new(),
            text: Rope::from_str("TODO Ship agenda fix\n"),
            ..Default::default()
        });
        let redo = e.eval("(org-agenda-redo)").unwrap().commands;
        assert!(
            has_item(&redo),
            "org-agenda-redo wiped *Org Agenda*: {redo:?}"
        );

        // Directory entries in *org-agenda-files* expand to their .org files.
        e.eval(&format!("(org-set-agenda-files (list {dir_str:?}))"))
            .unwrap();
        let listed = v(&e, "(org--agenda-file-list)");
        assert!(
            listed.contains("todo.org"),
            "expected directory entry to expand to todo.org, got {listed}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn org_latex_export_escapes_special_characters() {
        let e = engine_at("a.org", "/tmp/a.org", "", 0, 0);
        let latex = v(
            &e,
            r##"(org--ast->latex (org-parse "#+TITLE: Cost $50 & 100% #1 {x} _u_ ~approx\n\n* Sec $10\nPrice $10, {braces}, a^2, ~code~, a ~ b, C:\\dir, [[http://x.com/a_b][l_k]].\n"))"##,
        );
        for expected in [
            r#"\\title{Cost \\$50 \\& 100\\% \\#1 \\{x\\} \\_u\\_ \\textasciitilde{}approx}"#,
            r#"\\section{Sec \\$10}"#,
            r#"Price \\$10, \\{braces\\}, a\\textasciicircum{}2, \\texttt{code}, a \\textasciitilde{} b, C:\\textbackslash{}dir"#,
            r#"\\href{http://x.com/a_b}{l\\_k}"#,
        ] {
            assert!(
                latex.contains(expected),
                "expected {expected} in LaTeX output:\n{latex}"
            );
        }
    }

    #[test]
    fn org_table_row_range_wide_align_malformed_formula_and_ordered_checkbox() {
        // 1. Same-column row range `@2..@3` in #+TBLFM: vsum(@2..@3).
        let tbl = "\
| Item | Price | Qty | Total |
|------+-------+-----+-------|
| Apple | 2.5 | 3 | 0 |
| Cafe | 10 | 2 | 0 |
| Sum | | | 0 |
#+TBLFM: $4=$2*$3::@4$4=vsum(@2..@3)
";
        let e = engine_at("t.org", "/tmp/t.org", tbl, 2, 0);
        let cmds = e.eval("(org-table-recalculate)").unwrap().commands;
        let out = cmds
            .iter()
            .find_map(|c| match c {
                EditorCommand::ReplaceRegion { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .expect("ReplaceRegion from org-table-recalculate");
        assert!(out.contains("7.5"), "missing row 1 total: {out}");
        assert!(out.contains("20"), "missing row 2 total: {out}");
        assert!(out.contains("27.5"), "missing vsum(@2..@3) total: {out}");

        // 2. Malformed formulas (`$2=1+`, `$2=-`) do not crash org--eval-rpn.
        let bad = "| A | B |\n|---+---|\n| 1 | 2 |\n#+TBLFM: $2=1+::$1=-\n";
        let e = engine_at("bad.org", "/tmp/bad.org", bad, 2, 0);
        let res = e.eval("(org-table-recalculate)").unwrap();
        assert!(
            res.commands
                .iter()
                .any(|c| matches!(c, EditorCommand::ReplaceRegion { .. })),
            "expected table replacement for malformed formula: {:?}",
            res.commands
        );

        // 3. Wide emoji/CJK cells align to display width (rocket = 2 columns).
        let wide = "| Name | Emoji |\n|---+---|\n| a | 🚀 |\n| long | 中文 |\n";
        let e = engine_at("w.org", "/tmp/w.org", wide, 2, 0);
        let cmds = e.eval("(org-table-align)").unwrap().commands;
        let aligned = cmds
            .iter()
            .find_map(|c| match c {
                EditorCommand::ReplaceRegion { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .expect("ReplaceRegion from org-table-align");
        // "Emoji" is width 5; "🚀" (width 2) pads 3 spaces + 1 cell-margin space = 4,
        // and "中文" (width 4) pads 1 space + 1 cell-margin space = 2.
        assert!(
            aligned.contains("| 🚀    |"),
            "misaligned emoji cell:\n{aligned}"
        );
        assert!(
            aligned.contains("| 中文  |"),
            "misaligned CJK cell:\n{aligned}"
        );

        // 4. Ordered list checkboxes (`1. [ ]`, `2) [X]`) toggle cleanly.
        let list = "1. [ ] first\n2) [X] second\n";
        let e = engine_at("cb.org", "/tmp/cb.org", list, 2, 0);
        let res = e.eval("(org-toggle-checkbox)").unwrap();
        assert_eq!(res.value.as_deref(), Some("#t"));
        assert!(res.commands.iter().any(|c| matches!(
            c,
            EditorCommand::ReplaceRegion { text, .. } if text == "1. [X] first"
        )));
        let e = engine_at("cb.org", "/tmp/cb.org", list, 15, 1);
        let res = e.eval("(org-toggle-checkbox)").unwrap();
        assert_eq!(res.value.as_deref(), Some("#t"));
        assert!(res.commands.iter().any(|c| matches!(
            c,
            EditorCommand::ReplaceRegion { text, .. } if text == "2) [ ] second"
        )));
    }

    #[test]
    fn org_multiline_planning_block_preserves_drawer_placement_and_repeaters() {
        let doc = "\
* TODO Task
DEADLINE: <2025-01-31 Fri>
SCHEDULED: <2025-01-20 Mon +1w>
Body text.
";
        let e = engine_at("plan.org", "/tmp/plan.org", doc, 0, 0);
        // Planning block spans lines 1..=2, so org--planning-end returns 2.
        assert_eq!(v(&e, "(org--planning-end 0)"), "2");
        // Repeater on the 2nd planning line is detected and shifted.
        assert_eq!(v(&e, "(org--has-repeater? 0)"), "#t");

        // org-clock-in inserts :LOGBOOK: AFTER line 2 (SCHEDULED), not between DEADLINE and SCHEDULED.
        let sched_end = doc.find("\nBody").unwrap();
        let clk_cmds = e.eval("(org-clock-in)").unwrap().commands;
        let inserted = clk_cmds
            .iter()
            .find_map(|c| match c {
                EditorCommand::ReplaceRegion { start, text, .. } if text.contains(":LOGBOOK:") => {
                    Some((*start, text.as_str()))
                }
                _ => None,
            })
            .expect("ReplaceRegion inserting :LOGBOOK:");
        assert_eq!(
            inserted.0, sched_end,
            ":LOGBOOK: inserted before SCHEDULED: {inserted:?}"
        );

        // org-entry-put inserts :PROPERTIES: AFTER line 2 (SCHEDULED).
        let prop_cmds = e
            .eval(r#"(org-entry-put 0 "OWNER" "ada")"#)
            .unwrap()
            .commands;
        let prop_ins = prop_cmds
            .iter()
            .find_map(|c| match c {
                EditorCommand::ReplaceRegion { start, text, .. }
                    if text.contains(":PROPERTIES:") =>
                {
                    Some((*start, text.as_str()))
                }
                _ => None,
            })
            .expect("ReplaceRegion inserting :PROPERTIES:");
        assert_eq!(
            prop_ins.0, sched_end,
            ":PROPERTIES: inserted before SCHEDULED: {prop_ins:?}"
        );

        // org--repeat-task shifts the +1w repeater on the 2nd planning line (2025-01-20 -> 2025-01-27).
        let rep_cmds = e.eval("(org--repeat-task 0)").unwrap().commands;
        assert!(
            rep_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { text, .. }
                    if text.contains("DEADLINE: <2025-01-31 Fri>")
                        && text.contains("SCHEDULED: <2025-01-27 Mon +1w>")
            )),
            "expected shifted 2nd planning line, got: {rep_cmds:?}"
        );
    }

    #[test]
    fn org_subtree_edits_preserve_trailing_newline_and_multiline_planning() {
        let doc = "* First\nBody 1\n* Second\nBody 2\n";
        let e = engine_at("notes.org", "/tmp/notes.org", doc, 0, 0);

        // org-move-subtree-down keeps trailing newline at EOF without inserting a blank line.
        let down_cmds = e.eval("(org-move-subtree-down)").unwrap().commands;
        assert!(
            down_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { text, .. }
                    if text == "* Second\nBody 2\n* First\nBody 1\n"
            )),
            "move-down corrupted trailing newline: {down_cmds:?}"
        );
        assert!(
            down_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::GotoLine(2))),
            "move-down landed on wrong line: {down_cmds:?}"
        );

        // org-move-subtree-up on the last subtree preserves trailing newline too.
        let e_up = engine_at("notes.org", "/tmp/notes.org", doc, 15, 2);
        let up_cmds = e_up.eval("(org-move-subtree-up)").unwrap().commands;
        assert!(
            up_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { text, .. }
                    if text == "* Second\nBody 2\n* First\nBody 1\n"
            )),
            "move-up corrupted trailing newline: {up_cmds:?}"
        );

        // org-insert-heading at EOF with trailing newline inserts before the trailing \n.
        let single = "* First\nBody 1\n";
        let e_ins = engine_at("notes.org", "/tmp/notes.org", single, 0, 0);
        let ins_cmds = e_ins.eval("(org-insert-heading)").unwrap().commands;
        assert!(
            ins_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::InsertAt { pos: 14, text } if text == "\n* "
            )),
            "insert-heading inserted past trailing newline: {ins_cmds:?}"
        );

        // org--inbuffer-refile preserves trailing newline in both directions.
        let ref_cmds = e.eval("(org--inbuffer-refile 0 2 1)").unwrap().commands;
        assert!(
            ref_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { text, .. }
                    if text == "* Second\nBody 2\n** First\nBody 1\n"
            )),
            "inbuffer-refile corrupted trailing newline: {ref_cmds:?}"
        );

        // org--capture-under-headline on the last headline keeps trailing newline & line index.
        let cap = v(
            &e,
            r#"(org--capture-under-headline "Notes" "* New" (split-many "* Notes\nExisting\n" "\n"))"#,
        );
        assert_eq!(cap, r#"("* Notes\nExisting\n** New\n" . 2)"#);

        // org--subtree-text excludes the trailing "" sentinel, and org--delete-subtree keeps \n.
        assert_eq!(
            v(&e_up, "(org--subtree-text 2)"),
            r#"(1 "* Second" "Body 2")"#
        );
        let del_cmds = e_up.eval("(org--delete-subtree 2)").unwrap().commands;
        assert!(
            del_cmds.iter().any(|c| matches!(
                c,
                EditorCommand::ReplaceRegion { start: 15, end: 31, text } if text.is_empty()
            )),
            "delete-subtree should drop last subtree while keeping preceding newline: {del_cmds:?}"
        );

        // org--block-add-property keeps all contiguous planning lines before :PROPERTIES:.
        assert_eq!(
            v(
                &e,
                r#"(org--block-add-property (list "* T" "SCHEDULED: <2026-05-01>" "DEADLINE: <2026-05-05>" "Body") ":ARCHIVE_TIME: [x]")"#
            ),
            r#"("* T" "SCHEDULED: <2026-05-01>" "DEADLINE: <2026-05-05>" "  :PROPERTIES:" "  :ARCHIVE_TIME: [x]" "  :END:" "Body")"#
        );

        // Read-only Org buffer refuses structural subtree mutations cleanly.
        e.set_snapshot(EditorSnapshot {
            name: "notes.org".into(),
            path: "/tmp/notes.org".into(),
            text: Rope::from_str(doc),
            point: 0,
            line: 0,
            read_only: true,
            ..Default::default()
        });
        for cmd in [
            "(org-move-subtree-down)",
            "(org-move-subtree-up)",
            "(org-insert-heading)",
        ] {
            let cmds = e.eval(cmd).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{cmd} should report read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::InsertAt { .. }
                        | EditorCommand::GotoChar(_)
                        | EditorCommand::GotoLine(_)
                )),
                "{cmd} should not mutate or move point on read-only: {cmds:?}"
            );
        }
    }

    #[test]
    fn markdown_wrap_and_org_table_commands_guard_read_only_buffers() {
        let (e, _rx) = ScriptEngine::new();
        for m in ["markdown", "org"] {
            crate::script::tests::helpers::load_with_deps(&e, m);
        }

        e.set_snapshot(EditorSnapshot {
            name: "doc.md".into(),
            path: "/tmp/doc.md".into(),
            text: Rope::from_str("hello world\n"),
            point: 0,
            read_only: true,
            ..Default::default()
        });
        for cmd in ["(md-bold)", "(md-italic)", "(md-code)"] {
            let cmds = e.eval(cmd).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{cmd} should echo read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::Insert(_)
                        | EditorCommand::ReplaceRegion { .. }
                        | EditorCommand::GotoChar(_)
                )),
                "{cmd} must not insert or shift point on read-only: {cmds:?}"
            );
        }

        e.set_snapshot(EditorSnapshot {
            name: "tbl.org".into(),
            path: "/tmp/tbl.org".into(),
            text: Rope::from_str("| a | b |\n| 1 | 2 |\n#+TBLFM: $2=$1*2\n"),
            point: 2,
            line: 0,
            read_only: true,
            ..Default::default()
        });
        for cmd in [
            "(org-table-align)",
            "(org-table-insert-row)",
            "(org-table-delete-row)",
            "(org-table-insert-column)",
            "(org-table-delete-column)",
            "(org-table-move-row-down)",
            "(org-table-move-column-right)",
            "(org-table-recalculate)",
        ] {
            let cmds = e.eval(cmd).unwrap().commands;
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
                "{cmd} should echo read-only: {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(
                    c,
                    EditorCommand::ReplaceRegion { .. } | EditorCommand::GotoChar(_)
                )),
                "{cmd} must not mutate or move point on read-only: {cmds:?}"
            );
        }
    }

    #[test]
    fn org_babel_refuses_read_only_buffers_without_executing() {
        let sentinel = std::env::temp_dir().join(format!(
            "macros-org-babel-ro-sentinel-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sentinel);

        let block_doc = format!(
            "#+begin_src bash\ntouch {}\necho HI\n#+end_src\n",
            sentinel.display()
        );
        let e = engine_at("b.org", "/tmp/b.org", &block_doc, 17, 1);
        e.set_snapshot(EditorSnapshot {
            name: "b.org".into(),
            path: "/tmp/b.org".into(),
            text: Rope::from_str(&block_doc),
            point: 17,
            line: 1,
            read_only: true,
            ..Default::default()
        });
        let block_cmds = e.eval("(org-babel-execute)").unwrap().commands;
        assert!(
            block_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
            "org-babel-execute should report read-only: {block_cmds:?}"
        );
        assert!(
            !block_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::ReplaceRegion { .. })),
            "org-babel-execute must not mutate read-only buffer: {block_cmds:?}"
        );

        let inline_doc = format!(
            "Run src_bash{{touch {}; echo HI}} here.\n",
            sentinel.display()
        );
        e.set_snapshot(EditorSnapshot {
            name: "b.org".into(),
            path: "/tmp/b.org".into(),
            text: Rope::from_str(&inline_doc),
            point: 6,
            line: 0,
            read_only: true,
            ..Default::default()
        });
        let inline_cmds = e.eval("(org-babel-execute-inline)").unwrap().commands;
        assert!(
            inline_cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::Message(m) if m == "Buffer is read-only")),
            "org-babel-execute-inline should report read-only: {inline_cmds:?}"
        );
        assert!(
            !sentinel.exists(),
            "read-only org-babel must not execute external shell code"
        );
    }
}
