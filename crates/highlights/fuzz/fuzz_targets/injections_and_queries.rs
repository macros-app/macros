#![no_main]

use std::cell::RefCell;
use std::path::Path;

use arbitrary::Arbitrary;
use highlights::{
    BUNDLED_LANGUAGES, Highlighter, Rope, language_for_extension, language_for_filename,
    language_for_path,
};
use libfuzzer_sys::fuzz_target;

const MAX_TEXT_BYTES: usize = 2048;

#[derive(Debug, Arbitrary)]
struct QueryAndInjectionInput {
    lang_idx: u8,
    markdown_text: String,
    fence_lang: String,
    fence_body: String,
    query_src: String,
    path_str: String,
    vp_start: u16,
    vp_end: u16,
}

thread_local! {
    static MD_HIGHLIGHTER: RefCell<Option<Highlighter>> = const { RefCell::new(None) };
    static HIGHLIGHTERS: RefCell<Vec<Option<Highlighter>>> =
        RefCell::new((0..BUNDLED_LANGUAGES.len()).map(|_| None).collect());
}

fn truncate_utf8(mut s: String, max_bytes: usize) -> String {
    if s.len() > max_bytes {
        let mut i = max_bytes;
        while i > 0 && !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
    }
    s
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

fuzz_target!(|input: QueryAndInjectionInput| {
    // 1. Path / filename / extension lookup helpers on arbitrary strings.
    let _ = language_for_path(Path::new(&input.path_str));
    let _ = language_for_filename(&input.path_str);
    let _ = language_for_extension(&input.path_str);

    // 2. Markdown language injections: both arbitrary markdown and explicit fenced blocks
    //    targeting bundled languages to stress sub-highlighter caching and span clipping.
    let md_raw = truncate_utf8(input.markdown_text, MAX_TEXT_BYTES / 2);
    let tag = if input.fence_lang.is_empty() {
        BUNDLED_LANGUAGES[(input.lang_idx as usize) % BUNDLED_LANGUAGES.len()].to_string()
    } else {
        truncate_utf8(input.fence_lang, 32)
    };
    let body = truncate_utf8(input.fence_body, MAX_TEXT_BYTES / 2);
    let combined = format!("{md_raw}\n```{tag}\n{body}\n```\n");
    let md_rope = Rope::from_str(&combined);
    let md_len = md_rope.len_bytes();

    MD_HIGHLIGHTER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let hl = slot.get_or_insert_with(|| {
            Highlighter::for_language("markdown").expect("markdown grammar must build")
        });

        hl.set_text(&md_rope);
        let full = hl.spans_in(&md_rope, 0..md_len);
        assert_tiles_range(&full, 0, md_len);

        // Second viewport query exercises the per-block injection span cache hit path.
        if md_len > 0 {
            let a = (input.vp_start as usize) % (md_len + 1);
            let b = (input.vp_end as usize) % (md_len + 1);
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            let sub = hl.spans_in(&md_rope, lo..hi);
            assert_tiles_range(&sub, lo, hi);
        }
    });

    // 3. Ad-hoc tree-sitter S-expression query compilation + capture execution.
    let lang_idx = (input.lang_idx as usize) % BUNDLED_LANGUAGES.len();
    let query_src = truncate_utf8(input.query_src, 512);
    let code_rope = Rope::from_str(&body);

    HIGHLIGHTERS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let hl = cache[lang_idx].get_or_insert_with(|| {
            Highlighter::for_language(BUNDLED_LANGUAGES[lang_idx])
                .expect("every BUNDLED_LANGUAGES entry must build")
        });
        hl.set_text(&code_rope);
        if let Some(caps) = hl.query_captures(&code_rope, &query_src) {
            for (_name, s, e, _kind) in caps {
                assert!(s <= e && e <= code_rope.len_bytes());
            }
        }
    });
});
