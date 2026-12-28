#![no_main]

use std::cell::RefCell;

use arbitrary::Arbitrary;
use highlights::{BUNDLED_LANGUAGES, Edit, Highlighter, Rope};
use libfuzzer_sys::fuzz_target;

const MAX_DOC_BYTES: usize = 2048;
const MAX_INSERT_BYTES: usize = 128;

#[derive(Debug, Arbitrary)]
struct FuzzEdit {
    start_hint: u16,
    end_hint: u16,
    insert: String,
}

#[derive(Debug, Arbitrary)]
struct IncrementalInput {
    lang_idx: u8,
    initial: String,
    edits: Vec<FuzzEdit>,
    probe_byte: u16,
    bracket_byte: usize,
    outdent_word: String,
}

thread_local! {
    static HIGHLIGHTERS: RefCell<Vec<Option<Highlighter>>> =
        RefCell::new((0..BUNDLED_LANGUAGES.len()).map(|_| None).collect());
}

fn byte_to_point(rope: &Rope, byte: usize) -> (usize, usize) {
    let clamped = byte.min(rope.len_bytes());
    let line = rope.byte_to_line(clamped);
    let line_start = rope.line_to_byte(line);
    (line, clamped - line_start)
}

fn clamp_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut i = max_bytes.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn clamp_rope_char_boundary(rope: &Rope, byte: usize) -> usize {
    let ch = rope.byte_to_char(byte.min(rope.len_bytes()));
    rope.char_to_byte(ch)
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

fuzz_target!(|input: IncrementalInput| {
    let lang_idx = (input.lang_idx as usize) % BUNDLED_LANGUAGES.len();

    let mut init = input.initial;
    if init.len() > MAX_DOC_BYTES {
        let cut = clamp_char_boundary(&init, MAX_DOC_BYTES);
        init.truncate(cut);
    }
    let mut rope = Rope::from_str(&init);

    HIGHLIGHTERS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let hl = cache[lang_idx].get_or_insert_with(|| {
            Highlighter::for_language(BUNDLED_LANGUAGES[lang_idx])
                .expect("every BUNDLED_LANGUAGES entry must build")
        });

        hl.set_text(&rope);

        // Apply a sequence of incremental edits and verify spans_in + indent queries.
        for fe in input.edits.into_iter().take(8) {
            if rope.len_bytes() > MAX_DOC_BYTES {
                break;
            }
            let len = rope.len_bytes();
            let a = clamp_rope_char_boundary(&rope, (fe.start_hint as usize) % (len + 1));
            let b = clamp_rope_char_boundary(&rope, (fe.end_hint as usize) % (len + 1));
            let (start_byte, old_end_byte) = if a <= b { (a, b) } else { (b, a) };

            let mut ins = fe.insert;
            if ins.len() > MAX_INSERT_BYTES {
                let cut = clamp_char_boundary(&ins, MAX_INSERT_BYTES);
                ins.truncate(cut);
            }

            let start_point = byte_to_point(&rope, start_byte);
            let old_end_point = byte_to_point(&rope, old_end_byte);

            let start_char = rope.byte_to_char(start_byte);
            let old_end_char = rope.byte_to_char(old_end_byte);
            rope.remove(start_char..old_end_char);
            rope.insert(start_char, &ins);

            let new_end_byte = start_byte + ins.len();
            let new_end_point = byte_to_point(&rope, new_end_byte);

            hl.apply_edit(&Edit {
                start_byte,
                old_end_byte,
                new_end_byte,
                start_point,
                old_end_point,
                new_end_point,
            });
            hl.reparse(&rope);

            let spans = hl.spans_in(&rope, 0..rope.len_bytes());
            assert_tiles_range(&spans, 0, rope.len_bytes());
        }

        // Exercise structural indentation, alignment, bracket matching, and line_shape.
        let len = rope.len_bytes();
        let anchor = (input.probe_byte as usize) % (len + 1);
        let (target_row, _) = byte_to_point(&rope, anchor);
        let ref_byte = rope.line_to_byte(target_row);

        let _ = hl.has_indent_query();
        let _ = hl.indent_level(&rope, anchor, ref_byte, target_row, Some(ref_byte));
        let _ = hl.indent_level(&rope, anchor, ref_byte, target_row, None);
        let _ = hl.align_column(&rope, anchor, ref_byte, target_row);
        let _ = hl.in_error(anchor);
        let _ = hl.bracket_match(input.bracket_byte);
        let _ = hl.is_outdent_token(&input.outdent_word);

        if rope.len_lines() > 0 {
            let line_idx = target_row.min(rope.len_lines() - 1);
            let line = rope.line(line_idx).to_string();
            let _ = hl.line_shape(&line);
        }
    });
});
