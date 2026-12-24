//! Macros adapter over the standalone [`byte_ot`] 1D UTF-8 Operational
//! Transformation crate.
//!
//! Re-exports the entire [`byte_ot`] API and adds [`apply_edits_to_buffer`] for
//! applying [`ByteEdit`] batches directly to Macros' Rope-backed [`Buffer`] in
//! `O(K log N)`.

pub use byte_ot::*;

use crate::buffer::Buffer;

/// Apply `edits` sequentially to a Rope-backed [`Buffer`] in `O(K log N)`
/// without copying the full text, returning `(clamped_applied, inverse)`.
pub fn apply_edits_to_buffer(
    buf: &mut Buffer,
    edits: &[ByteEdit],
) -> (Vec<ByteEdit>, Vec<ByteEdit>) {
    let mut applied = Vec::with_capacity(edits.len());
    let mut inverse = Vec::with_capacity(edits.len());
    for e in edits {
        let len = buf.len();
        let s = buf.snap(e.start.min(len));
        let end = buf.snap(e.end.min(len)).max(s);
        let removed = buf.slice_to_string(s..end);
        buf.replace(s..end, &e.text);
        let new_end = s + e.text.len();
        applied.push(ByteEdit::new(s, end, e.text.clone()));
        inverse.push(ByteEdit::new(s, new_end, removed));
    }
    inverse.reverse();
    (applied, inverse)
}
