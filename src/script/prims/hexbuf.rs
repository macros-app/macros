//! The hex buffer primitives (see `scheme/hex.scm` for the overview): reads
//! from the published [`HexSnapshot`](crate::script::HexSnapshot), and queued
//! [`HexOp`](crate::hexview::cmd::HexOp)s for the operations that take an
//! argument.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    use crate::hexview::cmd::HexOp;
    let EngineShared {
        queue, snapshot, ..
    } = ctx;
    reg.section(Section::Hex);
    // `(hex-buffer?)` → #t when the active buffer is open in hex mode.
    register_snapshot_read(reg, snapshot, "hex-buffer?", |s| s.hex.is_some());
    // `(hex-offset)` → current cursor byte offset in the active hex buffer (0 outside hex mode).
    register_snapshot_read(reg, snapshot, "hex-offset", |s| {
        s.hex.as_ref().map_or(0, |h| h.offset)
    });
    // `(hex-size)` → total byte length of the active hex buffer (0 outside hex mode).
    register_snapshot_read(reg, snapshot, "hex-size", |s| {
        s.hex.as_ref().map_or(0, |h| h.size)
    });
    // `(hex-selection)` → `(start end)` byte range of the active hex selection, or `()` when none.
    register_snapshot_read(reg, snapshot, "hex-selection", |s| {
        s.hex
            .as_ref()
            .and_then(|h| h.selection)
            .map_or_else(Vec::new, |(a, b)| vec![a, b])
    });
    // The byte at point, or #f at the append slot / outside a hex buffer.
    register_snapshot_read(reg, snapshot, "hex-byte", |s| {
        s.hex.as_ref().and_then(|h| h.byte).map(|b| b as usize)
    });
    // `(hex-goto-offset spec)` — jump to an offset: hex (`"0x1f0"`), decimal (`"496"`), relative (`"+16"` / `"-8"`), or percentage (`"50%"`).
    register_unary(reg, queue, "hex-goto-offset", |s: String| {
        EditorCommand::HexOp(HexOp::Goto(s))
    });
    // `(hex-search-forward-for pattern)` — search forward for spaced/unspaced hex bytes (e.g. `"de ad"`) or ASCII text.
    register_unary(reg, queue, "hex-search-forward-for", |s: String| {
        EditorCommand::HexOp(HexOp::Search {
            pattern: s,
            forward: true,
        })
    });
    // `(hex-search-backward-for pattern)` — search backward for spaced/unspaced hex bytes or ASCII text.
    register_unary(reg, queue, "hex-search-backward-for", |s: String| {
        EditorCommand::HexOp(HexOp::Search {
            pattern: s,
            forward: false,
        })
    });
    // `(hex-fill pattern)` — fill the current hex selection (or byte at point) with repeating hex bytes or ASCII.
    register_unary(reg, queue, "hex-fill", |s: String| {
        EditorCommand::HexOp(HexOp::Fill(s))
    });
    // `(hex-insert pattern)` — insert hex bytes (e.g. `"aa bb"`) or ASCII bytes at point.
    register_unary(reg, queue, "hex-insert", |s: String| {
        EditorCommand::HexOp(HexOp::Insert(s))
    });
    // `(hex-type text)` — type raw characters into the active column (unspaced hex digits like `"dead"` in the hex column, or ASCII in the text column).
    register_unary(reg, queue, "hex-type", |s: String| {
        EditorCommand::HexOp(HexOp::Type(s))
    });
    // `(hex-set-row-width bytes)` — set bytes per row (0 for auto-fit).
    register_unary(reg, queue, "hex-set-row-width", |n: usize| {
        EditorCommand::HexOp(HexOp::RowWidth(n))
    });
    // `(hex-set-group-size bytes)` — set hex byte grouping width (e.g. 1, 2, 4, or 8).
    register_unary(reg, queue, "hex-set-group-size", |n: usize| {
        EditorCommand::HexOp(HexOp::GroupSize(n))
    });
    // `(hex-find-file path)` — open `path` directly in hex mode.
    register_unary(reg, queue, "hex-find-file", EditorCommand::HexFindFile);
}
