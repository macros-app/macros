//! Lightweight, TP1-convergent 1D UTF-8 byte-range Operational Transformation (OT),
//! cursor shifting, bounded revision ring buffer, and origin-tagged selective undo.
//!
//! Host-authoritative model with mathematically exact TP1 convergence:
//! - For every pair of concurrent [`ByteEdit`]s `(a, b)` with distinct
//!   `ClientId`s `(ca, cb)`:
//!   `apply(apply(doc, b), transform_edit(a, b, ca, cb)) == apply(apply(doc, a), transform_edit(b, a, cb, ca))`.
//! - Multi-edit batches are transformed via the 2D OT grid [`transform_batch`].
//! - Full-buffer replacements push an explicit `full_replace` barrier so stale
//!   clients always receive a resync signal rather than applying edits at
//!   corrupted offsets.
//! - Selective undo marks undo entries with `is_undo = true` so repeated undos
//!   walk backward through history instead of oscillating.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Stable identifier for a connected client (`0` is reserved for the host).
pub type ClientId = u64;

/// Client ID reserved for edits originating on the host itself.
pub const HOST_CLIENT_ID: ClientId = 0;

/// Maximum committed revisions retained in a document's ring log before a stale
/// client must resync with a fresh snapshot.
pub const REVISION_LOG_CAP: usize = 256;

/// A single UTF-8 byte-range replacement (`doc[start..end] = text`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteEdit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

impl ByteEdit {
    pub fn new(start: usize, end: usize, text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            text: text.into(),
        }
    }

    /// Net change in byte length (`new_len - old_len`).
    pub fn delta(&self) -> isize {
        self.text.len() as isize - (self.end.saturating_sub(self.start)) as isize
    }
}

/// One committed edit batch stored in [`RevisionLog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedRevision {
    pub rev: u64,
    pub origin_client: ClientId,
    /// Forward edits applied in sequence to reach `rev` from `rev - 1`.
    pub edits: Vec<ByteEdit>,
    /// Inverse edits (in sequence) that would undo `edits` at `rev`.
    pub inverse: Vec<ByteEdit>,
    /// Whether this revision has already been selectively undone.
    pub undone: bool,
    /// True if this revision was itself produced by a selective undo (so
    /// subsequent undos skip it and walk further back in history).
    pub is_undo: bool,
    /// True if the entire document was replaced out-of-band (acts as a hard
    /// rebase barrier forcing resync for older `base_rev`).
    pub full_replace: bool,
}

/// Shift a byte offset `pos` past a single applied `edit`.
///
/// When `bias_right` is `true`, an insertion strictly *at* `pos` pushes `pos`
/// to the right (standard caret behavior when someone else types ahead of or
/// right at your cursor); when `false`, `pos` stays anchored before the insert.
pub fn transform_pos(pos: usize, edit: &ByteEdit, bias_right: bool) -> usize {
    let start = edit.start;
    let end = edit.end.max(start);
    let inserted_len = edit.text.len();
    if pos < start {
        pos
    } else if pos == start {
        if start == end {
            if bias_right {
                pos.saturating_add(inserted_len)
            } else {
                pos
            }
        } else {
            start
        }
    } else if pos >= end {
        pos.saturating_sub(end - start)
            .saturating_add(inserted_len)
            .max(start)
    } else {
        start
    }
}

/// Shift `offset` past an edit spanning `sb..eb` that inserted `tb_len` bytes,
/// using overflow-safe unsigned saturating arithmetic.
fn shift_offset(offset: usize, sb: usize, eb: usize, tb_len: usize) -> usize {
    offset.saturating_sub(eb - sb).saturating_add(tb_len)
}

/// Transform `incoming` (authored concurrently against the same base document
/// as `prior`) so it can be applied *after* `prior` has already been applied.
///
/// Satisfies exact TP1 convergence for ALL disjoint, touching, overlapping,
/// enclosing, and insert-inside-replace pairs when `incoming_client != prior_client`:
/// - Ordering of concurrent inserted text uses `(start, client_id)` so the
///   earlier-starting edit (or lower `ClientId` on equal start, host `0` first)
///   lands on the left.
pub fn transform_edit(
    incoming: &ByteEdit,
    prior: &ByteEdit,
    incoming_client: ClientId,
    prior_client: ClientId,
) -> ByteEdit {
    let sa = incoming.start;
    let ea = incoming.end.max(sa);
    let sb = prior.start;
    let eb = prior.end.max(sb);
    let tb_len = prior.text.len();

    // Case 1: Both are pure insertions at the exact same offset.
    if sa == ea && sb == eb && sa == sb {
        let pos = if incoming_client < prior_client {
            sa
        } else {
            sa.saturating_add(tb_len)
        };
        return ByteEdit::new(pos, pos, incoming.text.clone());
    }

    // Case 2: Incoming is completely before (or touches left of) prior.
    if ea <= sb {
        return ByteEdit::new(sa, ea, incoming.text.clone());
    }

    // Case 3: Incoming is completely after (or touches right of) prior.
    if sa >= eb {
        let s = shift_offset(sa, sb, eb, tb_len);
        let e = shift_offset(ea, sb, eb, tb_len).max(s);
        return ByteEdit::new(s, e, incoming.text.clone());
    }

    // Overlapping cases (`sa < eb && sb < ea`):
    // Both deleted ranges union to `[min(sa, sb), max(ea, eb))`, and the
    // inserted strings concatenate in deterministic order `(sa, ca) < (sb, cb)`.
    let incoming_before = (sa < sb) || (sa == sb && incoming_client < prior_client);

    if sa < sb && ea > eb {
        // Incoming strictly encloses prior (including prior being a pure insert
        // strictly inside incoming's replaced range). `incoming_before` is true.
        let new_end = shift_offset(ea, sb, eb, tb_len).max(sa);
        let mut combined = String::with_capacity(incoming.text.len() + tb_len);
        combined.push_str(&incoming.text);
        combined.push_str(&prior.text);
        ByteEdit::new(sa, new_end, combined)
    } else if sa >= sb && ea <= eb {
        // Prior encloses incoming (including equal range and incoming being a
        // pure insert strictly inside prior's deleted range).
        let pos = if incoming_before {
            sb
        } else {
            sb.saturating_add(tb_len)
        };
        ByteEdit::new(pos, pos, incoming.text.clone())
    } else if sa < sb {
        // Incoming overlaps left side of prior (`sa < sb && ea <= eb`).
        ByteEdit::new(sa, sb, incoming.text.clone())
    } else if incoming_before {
        // Same start (`sa == sb`), incoming extends past `eb`, and `ca < cb`.
        let new_end = shift_offset(ea, sb, eb, tb_len).max(sb);
        let mut combined = String::with_capacity(incoming.text.len() + tb_len);
        combined.push_str(&incoming.text);
        combined.push_str(&prior.text);
        ByteEdit::new(sb, new_end, combined)
    } else {
        // Incoming overlaps right side of prior (`sa >= sb && ea > eb`, `!incoming_before`).
        let new_start = sb.saturating_add(tb_len);
        let new_end = shift_offset(ea, sb, eb, tb_len).max(new_start);
        ByteEdit::new(new_start, new_end, incoming.text.clone())
    }
}

/// Transform two concurrent sequential edit batches `(incoming, prior)` through
/// the full 2D OT grid, returning `(incoming_after_prior, prior_after_incoming)`.
pub fn transform_batch(
    incoming: &[ByteEdit],
    prior: &[ByteEdit],
    incoming_client: ClientId,
    prior_client: ClientId,
) -> (Vec<ByteEdit>, Vec<ByteEdit>) {
    let mut cur_inc = incoming.to_vec();
    let mut cur_pri = prior.to_vec();
    for p in &mut cur_pri {
        for e in &mut cur_inc {
            let new_e = transform_edit(e, p, incoming_client, prior_client);
            let new_p = transform_edit(p, e, prior_client, incoming_client);
            *e = new_e;
            *p = new_p;
        }
    }
    (cur_inc, cur_pri)
}

/// Apply `edits` sequentially to an in-memory UTF-8 `String`, clamping every
/// range to valid UTF-8 char boundaries and returning both the actually-applied
/// clamped edits and their exact inverse edits.
pub fn apply_edits_to_string(
    doc: &mut String,
    edits: &[ByteEdit],
) -> (Vec<ByteEdit>, Vec<ByteEdit>) {
    let mut applied = Vec::with_capacity(edits.len());
    let mut inverse = Vec::with_capacity(edits.len());
    for e in edits {
        let s = clamp_char_boundary(doc, e.start);
        let end = clamp_char_boundary(doc, e.end).max(s);
        let removed = doc[s..end].to_string();
        doc.replace_range(s..end, &e.text);
        let new_end = s + e.text.len();
        applied.push(ByteEdit::new(s, end, e.text.clone()));
        inverse.push(ByteEdit::new(s, new_end, removed));
    }
    inverse.reverse();
    (applied, inverse)
}

/// Floor `byte` down to the nearest valid UTF-8 char boundary in `s` (clamped
/// to `s.len()`).
pub fn clamp_char_boundary(s: &str, byte: usize) -> usize {
    let mut i = byte.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Bounded ring log of committed revisions for one text document on the host.
#[derive(Debug, Clone)]
pub struct RevisionLog {
    current_rev: u64,
    cap: usize,
    entries: VecDeque<CommittedRevision>,
}

impl Default for RevisionLog {
    fn default() -> Self {
        Self::new(0)
    }
}

impl RevisionLog {
    pub fn new(initial_rev: u64) -> Self {
        Self {
            current_rev: initial_rev,
            cap: REVISION_LOG_CAP,
            entries: VecDeque::with_capacity(REVISION_LOG_CAP),
        }
    }

    pub fn current_rev(&self) -> u64 {
        self.current_rev
    }

    /// The earliest base revision from which we can still rebase without a
    /// full snapshot resync.
    pub fn oldest_base_rev(&self) -> u64 {
        self.entries
            .front()
            .map(|e| e.rev.saturating_sub(1))
            .unwrap_or(self.current_rev)
    }

    /// Record a freshly applied edit batch and return its new `rev`.
    /// Clears `origin_client`'s redo stack (any prior undone-via-undo entries)
    /// because a fresh normal edit starts a new branch of history.
    pub fn push(
        &mut self,
        origin_client: ClientId,
        edits: Vec<ByteEdit>,
        inverse: Vec<ByteEdit>,
    ) -> u64 {
        for e in &mut self.entries {
            if e.origin_client == origin_client && e.is_undo && !e.undone {
                e.undone = true;
            }
        }
        self.push_entry(origin_client, edits, inverse, false, false)
    }

    /// Record a selective-undo edit batch so subsequent undos skip it while
    /// [`Self::prepare_selective_redo`] can reverse it.
    pub fn push_undo(
        &mut self,
        origin_client: ClientId,
        edits: Vec<ByteEdit>,
        inverse: Vec<ByteEdit>,
    ) -> u64 {
        self.push_entry(origin_client, edits, inverse, true, false)
    }

    /// Record a selective-redo edit batch (undoable again via
    /// [`Self::prepare_selective_undo`], without clearing any remaining older
    /// undo entries on `origin_client`'s redo stack).
    pub fn push_redo(
        &mut self,
        origin_client: ClientId,
        edits: Vec<ByteEdit>,
        inverse: Vec<ByteEdit>,
    ) -> u64 {
        self.push_entry(origin_client, edits, inverse, false, false)
    }

    /// Record a full-document replacement barrier (forces resync for older `base_rev`).
    pub fn push_full_replace(&mut self, origin_client: ClientId) -> u64 {
        self.push_entry(origin_client, Vec::new(), Vec::new(), false, true)
    }

    fn push_entry(
        &mut self,
        origin_client: ClientId,
        edits: Vec<ByteEdit>,
        inverse: Vec<ByteEdit>,
        is_undo: bool,
        full_replace: bool,
    ) -> u64 {
        self.current_rev += 1;
        let rev = self.current_rev;
        if self.entries.len() == self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(CommittedRevision {
            rev,
            origin_client,
            edits,
            inverse,
            undone: false,
            is_undo,
            full_replace,
        });
        rev
    }

    /// Return all committed revisions strictly newer than `since_rev`, or `None`
    /// if `since_rev` has fallen off the ring buffer or crossed a full-replace
    /// barrier (caller must send a fresh snapshot).
    pub fn deltas_since(&self, since_rev: u64) -> Option<Vec<&CommittedRevision>> {
        if since_rev > self.current_rev || since_rev < self.oldest_base_rev() {
            return None;
        }
        if since_rev == self.current_rev {
            return Some(Vec::new());
        }
        let deltas: Vec<&CommittedRevision> =
            self.entries.iter().filter(|e| e.rev > since_rev).collect();
        if deltas.iter().any(|d| d.full_replace) {
            return None;
        }
        Some(deltas)
    }

    /// Rebase `incoming` edits authored against `base_rev` forward to
    /// `self.current_rev`. Returns `None` if `base_rev` is too old or crossed a
    /// full-replace barrier (caller must send resync + fresh snapshot).
    pub fn rebase_edits(
        &self,
        base_rev: u64,
        incoming: &[ByteEdit],
        incoming_client: ClientId,
    ) -> Option<Vec<ByteEdit>> {
        if base_rev > self.current_rev || base_rev < self.oldest_base_rev() {
            return None;
        }
        let mut cur: Vec<ByteEdit> = incoming.to_vec();
        for prior_rev in self.entries.iter().filter(|e| e.rev > base_rev) {
            if prior_rev.full_replace {
                return None;
            }
            let (next_cur, _) = transform_batch(
                &cur,
                &prior_rev.edits,
                incoming_client,
                prior_rev.origin_client,
            );
            cur = next_cur;
        }
        Some(cur)
    }

    /// Compute a selective undo edit batch for `target_client`: finds the most
    /// recent non-undone, non-undo, non-barrier revision authored by
    /// `target_client`, marks it undone, and rebases its inverse edits forward
    /// through every subsequent revision.
    pub fn prepare_selective_undo(&mut self, target_client: ClientId) -> Option<Vec<ByteEdit>> {
        let idx = self.entries.iter().rposition(|e| {
            e.origin_client == target_client && !e.undone && !e.is_undo && !e.full_replace
        })?;
        let target_rev = self.entries[idx].rev;
        if self
            .entries
            .iter()
            .any(|e| e.rev > target_rev && e.full_replace)
        {
            return None;
        }
        let mut inverse = self.entries[idx].inverse.clone();
        self.entries[idx].undone = true;
        for later in self.entries.iter().filter(|e| e.rev > target_rev) {
            let (next_inv, _) =
                transform_batch(&inverse, &later.edits, target_client, later.origin_client);
            inverse = next_inv;
        }
        Some(inverse)
    }

    /// Compute a selective redo edit batch for `target_client`: finds the most
    /// recent non-redone selective-undo revision authored by `target_client`,
    /// marks it consumed (`undone = true`), and rebases its inverse edits
    /// forward through every subsequent revision.
    pub fn prepare_selective_redo(&mut self, target_client: ClientId) -> Option<Vec<ByteEdit>> {
        let idx = self.entries.iter().rposition(|e| {
            e.origin_client == target_client && e.is_undo && !e.undone && !e.full_replace
        })?;
        let target_rev = self.entries[idx].rev;
        if self
            .entries
            .iter()
            .any(|e| e.rev > target_rev && e.full_replace)
        {
            return None;
        }
        let mut inverse = self.entries[idx].inverse.clone();
        self.entries[idx].undone = true;
        for later in self.entries.iter().filter(|e| e.rev > target_rev) {
            let (next_inv, _) =
                transform_batch(&inverse, &later.edits, target_client, later.origin_client);
            inverse = next_inv;
        }
        Some(inverse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_inserts_at_same_offset_converge_deterministically() {
        let mut host_doc = "hello".to_string();
        let mut log = RevisionLog::new(0);

        let host_edit = ByteEdit::new(0, 0, "A");
        let (a0, i0) = apply_edits_to_string(&mut host_doc, std::slice::from_ref(&host_edit));
        log.push(0, a0, i0);
        assert_eq!(host_doc, "Ahello");

        let client_edit = ByteEdit::new(0, 0, "B");
        let rebased = log
            .rebase_edits(0, std::slice::from_ref(&client_edit), 1)
            .unwrap();
        let (a1, i1) = apply_edits_to_string(&mut host_doc, &rebased);
        log.push(1, a1, i1);
        assert_eq!(host_doc, "ABhello");

        let mut client_doc = "hello".to_string();
        apply_edits_to_string(&mut client_doc, &[client_edit]);
        let host_vs_client = transform_edit(&host_edit, &ByteEdit::new(0, 0, "B"), 0, 1);
        apply_edits_to_string(&mut client_doc, &[host_vs_client]);
        assert_eq!(client_doc, host_doc);
    }

    #[test]
    fn tp1_property_holds_for_all_overlapping_and_batch_cases() {
        let mut seed = 0x517c_c1b7_2722_0a95u64;
        let mut next = || -> usize {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        let tokens = ["", "X", "AA", "bbb", "1234"];
        let base = "0123456789abcdef";

        for _ in 0..2000 {
            let n = base.len();
            let s1 = next() % (n + 1);
            let e1 = s1 + (next() % (n + 1 - s1));
            let t1 = tokens[next() % tokens.len()];
            let s2 = next() % (n + 1);
            let e2 = s2 + (next() % (n + 1 - s2));
            let t2 = tokens[next() % tokens.len()];

            let a = ByteEdit::new(s1, e1, t1);
            let b = ByteEdit::new(s2, e2, t2);
            let a_after_b = transform_edit(&a, &b, 1, 2);
            let b_after_a = transform_edit(&b, &a, 2, 1);

            let mut d1 = base.to_string();
            apply_edits_to_string(&mut d1, &[a.clone(), b_after_a]);
            let mut d2 = base.to_string();
            apply_edits_to_string(&mut d2, &[b.clone(), a_after_b]);
            assert_eq!(d1, d2, "TP1 failed for a={a:?} vs b={b:?}");
        }

        for _ in 0..300 {
            let mut mk_batch = || {
                let mut cur = base.to_string();
                let count = 1 + (next() % 3);
                let mut batch = Vec::with_capacity(count);
                for _ in 0..count {
                    let n = cur.len();
                    let s = next() % (n + 1);
                    let e = s + (next() % (n + 1 - s));
                    let t = tokens[next() % tokens.len()];
                    let ed = ByteEdit::new(s, e, t);
                    apply_edits_to_string(&mut cur, std::slice::from_ref(&ed));
                    batch.push(ed);
                }
                batch
            };
            let ba = mk_batch();
            let bb = mk_batch();
            let (ba_p, bb_p) = transform_batch(&ba, &bb, 1, 2);

            let mut d1 = base.to_string();
            apply_edits_to_string(&mut d1, &ba);
            apply_edits_to_string(&mut d1, &bb_p);

            let mut d2 = base.to_string();
            apply_edits_to_string(&mut d2, &bb);
            apply_edits_to_string(&mut d2, &ba_p);
            assert_eq!(d1, d2, "Batch TP1 failed for ba={ba:?} vs bb={bb:?}");
        }
    }

    #[test]
    fn disjoint_and_overlapping_edits_rebase_cleanly() {
        let mut doc = "0123456789".to_string();
        let mut log = RevisionLog::new(0);

        let (a1, i1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(1, 3, "ABCDE")]);
        log.push(1, a1, i1);
        assert_eq!(doc, "0ABCDE3456789");

        let rebased = log.rebase_edits(0, &[ByteEdit::new(7, 9, "")], 2).unwrap();
        assert_eq!(rebased, vec![ByteEdit::new(10, 12, "")]);
        let (a2, i2) = apply_edits_to_string(&mut doc, &rebased);
        log.push(2, a2, i2);
        assert_eq!(doc, "0ABCDE34569");
    }

    #[test]
    fn selective_undo_walks_back_without_oscillating() {
        let mut doc = "hello world".to_string();
        let mut log = RevisionLog::new(0);

        let (a1, i1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(11, 11, "!")]);
        log.push(1, a1, i1);
        let (a2, i2) = apply_edits_to_string(&mut doc, &[ByteEdit::new(0, 0, "oh ")]);
        log.push(0, a2, i2);
        let (a3, i3) = apply_edits_to_string(&mut doc, &[ByteEdit::new(15, 15, "?")]);
        log.push(1, a3, i3);
        assert_eq!(doc, "oh hello world!?");

        let u1 = log.prepare_selective_undo(1).unwrap();
        let (au1, iu1) = apply_edits_to_string(&mut doc, &u1);
        log.push_undo(1, au1, iu1);
        assert_eq!(doc, "oh hello world!");

        let u2 = log.prepare_selective_undo(1).unwrap();
        let (au2, iu2) = apply_edits_to_string(&mut doc, &u2);
        log.push_undo(1, au2, iu2);
        assert_eq!(doc, "oh hello world");

        assert!(log.prepare_selective_undo(1).is_none());
    }

    #[test]
    fn full_replace_barrier_forces_resync() {
        let mut log = RevisionLog::new(0);
        log.push(
            0,
            vec![ByteEdit::new(0, 0, "a")],
            vec![ByteEdit::new(0, 1, "")],
        );
        log.push_full_replace(0);
        assert!(
            log.rebase_edits(0, &[ByteEdit::new(0, 0, "x")], 1)
                .is_none()
        );
        assert!(log.deltas_since(0).is_none());
        assert!(log.prepare_selective_undo(0).is_none());
    }

    #[test]
    fn crlf_and_multibyte_utf8_clamping() {
        let mut doc = "café\r\nline2".to_string();
        let (applied, _) = apply_edits_to_string(&mut doc, &[ByteEdit::new(4, 4, "X")]);
        assert_eq!(applied[0].start, 3);
        assert_eq!(doc, "cafXé\r\nline2");
        assert!(doc.contains("\r\n"));
    }

    #[test]
    fn ring_overflow_signals_resync_required() {
        let mut log = RevisionLog::new(0);
        for _ in 0..(REVISION_LOG_CAP + 10) {
            log.push(
                0,
                vec![ByteEdit::new(0, 0, "a")],
                vec![ByteEdit::new(0, 1, "")],
            );
        }
        assert!(log.deltas_since(0).is_none());
        assert!(
            log.rebase_edits(0, &[ByteEdit::new(0, 0, "x")], 1)
                .is_none()
        );
        assert!(log.deltas_since(log.oldest_base_rev()).is_some());
    }

    #[test]
    fn cursor_shift_respects_bias() {
        let ins = ByteEdit::new(5, 5, "xyz");
        assert_eq!(transform_pos(5, &ins, true), 8);
        assert_eq!(transform_pos(5, &ins, false), 5);
        assert_eq!(transform_pos(7, &ins, false), 10);
        assert_eq!(transform_pos(2, &ins, true), 2);

        let del = ByteEdit::new(3, 8, "");
        assert_eq!(transform_pos(5, &del, true), 3);
        assert_eq!(transform_pos(10, &del, true), 5);
    }

    #[test]
    fn selective_redo_replays_undone_edits_and_converges_across_concurrent_peers() {
        let mut doc = String::new();
        let mut log = RevisionLog::new(0);

        // Client 1 inserts "A", then "B" -> "AB".
        let (a1, i1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(0, 0, "A")]);
        log.push(1, a1, i1);
        let (a2, i2) = apply_edits_to_string(&mut doc, &[ByteEdit::new(1, 1, "B")]);
        log.push(1, a2, i2);
        assert_eq!(doc, "AB");

        // Client 1 undoes B, then undoes A -> "".
        let u1 = log.prepare_selective_undo(1).unwrap();
        let (au1, iu1) = apply_edits_to_string(&mut doc, &u1);
        log.push_undo(1, au1, iu1);
        assert_eq!(doc, "A");

        let u2 = log.prepare_selective_undo(1).unwrap();
        let (au2, iu2) = apply_edits_to_string(&mut doc, &u2);
        log.push_undo(1, au2, iu2);
        assert_eq!(doc, "");

        // Client 2 concurrently inserts "X" at 0 -> "X".
        let (ac2, ic2) = apply_edits_to_string(&mut doc, &[ByteEdit::new(0, 0, "X")]);
        log.push(2, ac2, ic2);
        assert_eq!(doc, "X");

        // Client 1 redoes A -> "AX" (tie-break client 1 < client 2 at offset 0),
        // then redoes B -> "ABX".
        let r1 = log.prepare_selective_redo(1).unwrap();
        let (ar1, ir1) = apply_edits_to_string(&mut doc, &r1);
        log.push_redo(1, ar1, ir1);
        assert_eq!(doc, "AX");

        let r2 = log.prepare_selective_redo(1).unwrap();
        let (ar2, ir2) = apply_edits_to_string(&mut doc, &r2);
        log.push_redo(1, ar2, ir2);
        assert_eq!(doc, "ABX");

        // Nothing left to redo for client 1.
        assert!(log.prepare_selective_redo(1).is_none());

        // Client 1 can undo B again, then a fresh edit "C" clears client 1's redo stack.
        let u3 = log.prepare_selective_undo(1).unwrap();
        let (au3, iu3) = apply_edits_to_string(&mut doc, &u3);
        log.push_undo(1, au3, iu3);
        assert_eq!(doc, "AX");

        let (ac1, ic1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(1, 1, "C")]);
        log.push(1, ac1, ic1);
        assert_eq!(doc, "ACX");
        assert!(log.prepare_selective_redo(1).is_none());
    }

    #[test]
    fn selective_redo_stops_at_full_replace_barrier() {
        let mut doc = String::new();
        let mut log = RevisionLog::new(0);
        let (a1, i1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(0, 0, "hi")]);
        log.push(1, a1, i1);
        let u1 = log.prepare_selective_undo(1).unwrap();
        let (au1, iu1) = apply_edits_to_string(&mut doc, &u1);
        log.push_undo(1, au1, iu1);
        log.push_full_replace(0);
        assert!(log.prepare_selective_redo(1).is_none());
    }
}
