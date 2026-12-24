//! Public API ergonomics & integration tests for the `highlights` crate.

use std::path::Path;

use highlights::prelude::*;

#[test]
fn language_resolution_covers_extensions_and_special_filenames() {
    assert_eq!(language_for_path(Path::new("src/main.rs")), Some("rust"));
    assert_eq!(language_for_path(Path::new("init.scm")), Some("scheme"));
    assert_eq!(language_for_path(Path::new("dune-project")), Some("scheme"));
    assert_eq!(language_for_path(Path::new("diagram.mmd")), Some("mermaid"));
    assert_eq!(language_for_path(Path::new("prog.rkt")), Some("racket"));
    assert_eq!(language_for_path(Path::new("unknown.zzzz")), None);
}

#[test]
fn incremental_edit_and_markdown_injection_work_via_top_level_api() {
    let mut rope = Rope::from_str("```rust\nfn add(a: i32) -> i32 { a + 1 }\n```\n");
    let mut hl = Highlighter::for_language("markdown").expect("markdown bundled");
    hl.set_text(&rope);

    let spans = hl.spans_in(&rope, 0..rope.len_bytes());
    assert!(
        spans.iter().any(|s| s.face == Some(Face::Keyword)),
        "expected injected Rust keyword face in markdown fenced block"
    );

    // Apply an incremental edit replacing `a + 1` with `"ok"`
    let pos = rope.to_string().find("a + 1").unwrap();
    let edit = Edit {
        start_byte: pos,
        old_end_byte: pos + 5,
        new_end_byte: pos + 4,
        start_point: (1, pos - 8),
        old_end_point: (1, pos - 8 + 5),
        new_end_point: (1, pos - 8 + 4),
    };
    rope.remove(pos..pos + 5);
    rope.insert(pos, "\"ok\"");
    hl.apply_edit(&edit);
    hl.reparse(&rope);

    let spans2 = hl.spans_in(&rope, 0..rope.len_bytes());
    assert!(spans2.iter().any(|s| s.face == Some(Face::String)));
}

#[test]
fn tree_literal_spans_and_vendored_grammars_work() {
    let rope = Rope::from_str("// comment\nlet s = \"hello\";\n");
    let mut hl = Highlighter::for_language("rust").unwrap();
    hl.set_text(&rope);
    let tree = hl.tree().expect("parsed tree");
    let lits = highlights::tree_literal_spans(tree);
    assert_eq!(lits.len(), 2);
    assert!(lits[0].comment);
    assert!(!lits[1].comment);

    // Verify vendored C grammars (Mermaid + Racket) link and highlight cleanly.
    for (lang, sample) in [
        ("mermaid", "graph TD\n  A[Start] --> B[End]\n"),
        ("racket", "#lang racket\n(define (square x) (* x x))\n"),
    ] {
        let r = Rope::from_str(sample);
        let mut h = Highlighter::for_language(lang).expect("vendored grammar should load");
        h.set_text(&r);
        let spans = h.spans_in(&r, 0..r.len_bytes());
        assert!(
            spans.iter().any(|s| s.face.is_some()),
            "vendored {lang} grammar should produce highlight spans"
        );
    }
}
