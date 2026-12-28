#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use byte_ot::{
    ByteEdit, RevisionLog, apply_edits_to_string, clamp_char_boundary, transform_batch,
    transform_edit, transform_pos,
};
use libfuzzer_sys::fuzz_target;

const MAX_DOC_BYTES: usize = 512;
const MAX_EDIT_TEXT: usize = 128;

#[derive(Debug, Arbitrary)]
struct ExtremeOpsInput {
    doc: String,
    edits_a: Vec<(usize, usize, String)>,
    edits_b: Vec<(usize, usize, String)>,
    client_a: u64,
    client_b: u64,
    pos1: usize,
    pos2: usize,
    clamp_idx: usize,
}

fn bound_edit(start: usize, end: usize, mut text: String) -> ByteEdit {
    if text.len() > MAX_EDIT_TEXT {
        let cut = clamp_char_boundary(&text, MAX_EDIT_TEXT);
        text.truncate(cut);
    }
    ByteEdit::new(start, end, text)
}

fuzz_target!(|data: &[u8]| {
    // 1. Untrusted JSON deserialization of `ByteEdit` and `Vec<ByteEdit>`.
    if let Ok(edit) = serde_json::from_slice::<ByteEdit>(data) {
        let re = serde_json::to_string(&edit).expect("ByteEdit must re-serialize");
        let parsed: ByteEdit = serde_json::from_str(&re).expect("ByteEdit must reparse");
        assert_eq!(parsed, edit);

        let bounded = bound_edit(edit.start, edit.end, edit.text);
        let mut doc = "café\r\n🚀hello world".to_string();
        let orig = doc.clone();
        let (_applied, inverse) = apply_edits_to_string(&mut doc, std::slice::from_ref(&bounded));
        apply_edits_to_string(&mut doc, &inverse);
        assert_eq!(doc, orig);

        let _ = transform_pos(0, &bounded, true);
        let _ = transform_pos(usize::MAX, &bounded, false);
    }

    if let Ok(edits) = serde_json::from_slice::<Vec<ByteEdit>>(data) {
        let bounded: Vec<ByteEdit> = edits
            .into_iter()
            .take(8)
            .map(|e| bound_edit(e.start, e.end, e.text))
            .collect();
        let mut doc = "héllo 🌍\r\nline2".to_string();
        let orig = doc.clone();
        let (_applied, inverse) = apply_edits_to_string(&mut doc, &bounded);
        apply_edits_to_string(&mut doc, &inverse);
        assert_eq!(doc, orig);
    }

    // 2. Arbitrary extreme `usize` offsets (including inverted `start > end`, `usize::MAX`,
    //    and mid-UTF-8-char offsets) across every public API.
    let mut u = Unstructured::new(data);
    if let Ok(inp) = ExtremeOpsInput::arbitrary(&mut u) {
        let mut doc = inp.doc;
        if doc.len() > MAX_DOC_BYTES {
            let cut = clamp_char_boundary(&doc, MAX_DOC_BYTES);
            doc.truncate(cut);
        }

        // `clamp_char_boundary` invariants.
        let clamped = clamp_char_boundary(&doc, inp.clamp_idx);
        assert!(clamped <= doc.len());
        assert!(doc.is_char_boundary(clamped));

        let ba: Vec<ByteEdit> = inp
            .edits_a
            .into_iter()
            .take(4)
            .map(|(s, e, t)| bound_edit(s, e, t))
            .collect();
        let bb: Vec<ByteEdit> = inp
            .edits_b
            .into_iter()
            .take(4)
            .map(|(s, e, t)| bound_edit(s, e, t))
            .collect();

        // No panics or UB on arbitrary offsets in transform_edit / transform_batch / transform_pos.
        if let (Some(ea), Some(eb)) = (ba.first(), bb.first()) {
            let _ = transform_edit(ea, eb, inp.client_a, inp.client_b);
            let _ = transform_edit(eb, ea, inp.client_b, inp.client_a);

            let (lo, hi) = if inp.pos1 <= inp.pos2 {
                (inp.pos1, inp.pos2)
            } else {
                (inp.pos2, inp.pos1)
            };
            for bias in [false, true] {
                let t_lo = transform_pos(lo, ea, bias);
                let t_hi = transform_pos(hi, ea, bias);
                assert!(
                    t_lo <= t_hi,
                    "transform_pos non-monotonic for lo={lo}, hi={hi}, ea={ea:?}, bias={bias}"
                );
            }
        }

        let (ba_p, bb_p) = transform_batch(&ba, &bb, inp.client_a, inp.client_b);

        // Apply + inverse round-trip on arbitrary raw/transformed edits never panics or corrupts UTF-8.
        let orig = doc.clone();
        let mut log = RevisionLog::new(0);
        let (a1, i1) = apply_edits_to_string(&mut doc, &ba);
        log.push(inp.client_a, a1, i1.clone());
        let (a2, i2) = apply_edits_to_string(&mut doc, &bb_p);
        log.push(inp.client_b, a2, i2.clone());

        // Rewind via inverses restores the exact original string.
        apply_edits_to_string(&mut doc, &i2);
        apply_edits_to_string(&mut doc, &i1);
        assert_eq!(doc, orig);

        let _ = log.rebase_edits(0, &ba_p, inp.client_a);
        let _ = log.deltas_since(0);
        let _ = log.deltas_since(u64::MAX);
        let _ = log.prepare_selective_undo(inp.client_a);
    }
});
