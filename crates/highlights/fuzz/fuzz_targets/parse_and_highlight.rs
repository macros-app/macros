#![no_main]

use std::cell::RefCell;

use highlights::{
    BUNDLED_LANGUAGES, Highlighter, Rope, tree_ancestors, tree_children, tree_comment_ranges,
    tree_literal_spans, tree_ranges_of_kinds,
};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 4096;

thread_local! {
    /// Reuse compiled `Highlighter`s per language so fuzzing measures parser,
    /// scanner, query execution, and span flattening rather than recompiling
    /// static `.scm` queries on every input.
    static HIGHLIGHTERS: RefCell<Vec<Option<Highlighter>>> =
        RefCell::new((0..BUNDLED_LANGUAGES.len()).map(|_| None).collect());
}

fn assert_tiles_range(spans: &[highlights::HlSpan], start: usize, end: usize) {
    if start >= end {
        assert!(spans.is_empty());
        return;
    }
    let mut pos = start;
    for s in spans {
        assert_eq!(s.range.start, pos, "gap or overlap in highlight spans");
        assert!(s.range.start < s.range.end, "empty highlight span");
        pos = s.range.end;
    }
    assert_eq!(pos, end, "highlight spans did not reach end of range");
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let lang_idx = (data[0] as usize) % BUNDLED_LANGUAGES.len();
    let probe_byte_hint = data[1] as usize;
    let slice_end_hint = data[2] as usize;
    let raw = &data[3..data.len().min(3 + MAX_INPUT_BYTES)];
    let text = String::from_utf8_lossy(raw);
    let rope = Rope::from_str(&text);
    let len = rope.len_bytes();

    HIGHLIGHTERS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let hl = cache[lang_idx].get_or_insert_with(|| {
            Highlighter::for_language(BUNDLED_LANGUAGES[lang_idx])
                .expect("every BUNDLED_LANGUAGES entry must build")
        });

        hl.set_text(&rope);

        // Full-document highlight tiling check.
        let full = hl.spans_in(&rope, 0..len);
        assert_tiles_range(&full, 0, len);

        // Viewport sub-range tiling check (arbitrary byte boundaries).
        if len > 0 {
            let a = probe_byte_hint % (len + 1);
            let b = slice_end_hint % (len + 1);
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            let sub = hl.spans_in(&rope, lo..hi);
            assert_tiles_range(&sub, lo, hi);

            let _ = hl.node_at(lo);
            let _ = hl.bracket_match(lo);
            let _ = hl.in_error(lo);

            if let Some(tree) = hl.tree() {
                let _ = tree_ancestors(tree, lo);
                let _ = tree_children(tree, lo, hi);
                let comments = tree_comment_ranges(tree, lo, hi);
                for (cs, ce) in comments {
                    assert!(cs >= lo && ce <= hi && cs < ce);
                }
                let lits = tree_literal_spans(tree);
                for lit in lits {
                    assert!(lit.start < lit.end && lit.end <= len);
                }
                let _ = tree_ranges_of_kinds(
                    tree,
                    &[
                        "function_item".to_string(),
                        "function_definition".to_string(),
                    ],
                );
            }
        }
    });
});
