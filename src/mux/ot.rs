//! 1D byte-range Operational Transformation (OT), cursor shifting, bounded
//! revision ring buffer, and origin-tagged selective undo for text buffers.
//!
//! Host-authoritative model:
//! - Every committed edit advances the buffer's monotonic `rev: u64`.
//! - When a remote client submits edits based on `base_rev < current_rev`,
//!   [`RevisionLog::rebase_edits`] transforms each incoming [`ByteEdit`]
//!   against every intervening committed edit using deterministic `client_id`
//!   tie-breaking (`HOST_CLIENT_ID = 0` wins ties before remote clients).
//! - Clients apply edits locally for 0 ms echo, then transform their inflight
//!   queue and local cursor/selection against incoming server deltas via
//!   [`transform_edit`] and [`transform_pos`].

use std::collections::VecDeque;

use super::ClientId;
use super::protocol::ByteEdit;

/// Maximum committed revisions retained in a buffer's ring log before a stale
/// client is asked to `ResyncRequired` with a fresh snapshot.
pub const REVISION_LOG_CAP: usize = 256;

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
}

/// Shift a byte offset `pos` past a single applied `edit`.
///
/// When `bias_right` is `true`, an insertion strictly *at* `pos` pushes `pos`
/// to the right (standard caret behavior when someone else types ahead of or
/// right at your cursor); when `false`, `pos` stays anchored before the insert.
pub fn transform_pos(pos: usize, edit: &ByteEdit, bias_right: bool) -> usize {
    let inserted_len = edit.text.len();
    if pos < edit.start {
        pos
    } else if pos == edit.start {
        if edit.start == edit.end {
            // Pure insertion at `pos`.
            if bias_right { pos + inserted_len } else { pos }
        } else {
            // Replacement/deletion starting at `pos`: stays at `edit.start`.
            edit.start
        }
    } else if pos >= edit.end {
        (pos as isize + edit.delta()).max(edit.start as isize) as usize
    } else {
        // Inside deleted range `[edit.start, edit.end)`: collapse to start of replacement.
        edit.start
    }
}

/// Transform `incoming` (authored concurrently against the same base document
/// as `prior`) so it can be applied *after* `prior` has already been applied.
///
/// Tie-breaking for concurrent pure insertions at the exact same byte offset:
/// the lower `ClientId` (host = `0`) lands on the left, the higher `ClientId`
/// shifts to the right.
pub fn transform_edit(
    incoming: &ByteEdit,
    prior: &ByteEdit,
    incoming_client: ClientId,
    prior_client: ClientId,
) -> ByteEdit {
    let prior_inserted = prior.text.len();

    // Case 1: Both are pure insertions at the exact same offset.
    if incoming.start == incoming.end && prior.start == prior.end && incoming.start == prior.start {
        let pos = if incoming_client < prior_client {
            incoming.start
        } else {
            incoming.start + prior_inserted
        };
        return ByteEdit::new(pos, pos, incoming.text.clone());
    }

    // Case 2: Incoming is strictly before prior.
    if incoming.end <= prior.start {
        return incoming.clone();
    }

    // Case 3: Incoming is strictly after prior.
    if incoming.start >= prior.end {
        let d = prior.delta();
        let s = (incoming.start as isize + d).max(0) as usize;
        let e = (incoming.end as isize + d).max(s as isize) as usize;
        return ByteEdit::new(s, e, incoming.text.clone());
    }

    // Case 4: Incoming is a pure insertion strictly inside prior's deleted range.
    if incoming.start == incoming.end {
        // Prior deleted the text around our insertion point; place the insert
        // right after prior's replacement (or at prior.start if incoming has
        // lower client_id).
        let pos = if incoming_client < prior_client {
            prior.start
        } else {
            prior.start + prior_inserted
        };
        return ByteEdit::new(pos, pos, incoming.text.clone());
    }

    // Case 5: Prior is a pure insertion strictly inside incoming's replaced range.
    if prior.start == prior.end {
        // Incoming's deleted span expands to include prior's insertion, OR
        // keep prior's insertion by shifting incoming's end past it. Keeping
        // prior's insertion intact when incoming is deleting around it would
        // split one edit into two; preserving single-edit invariants shifts
        // `end` by `prior_inserted` so the replaced span remains well-formed.
        return ByteEdit::new(
            incoming.start,
            incoming.end + prior_inserted,
            incoming.text.clone(),
        );
    }

    // Case 6: Overlapping non-empty replacements/deletions.
    // Any portion of `incoming` that overlapped `prior` was already removed by
    // `prior`. Map `incoming.start` and `incoming.end` cleanly around `prior`.
    let new_start = if incoming.start < prior.start {
        incoming.start
    } else {
        prior.start + prior_inserted
    };
    let new_end = if incoming.end <= prior.end {
        if incoming.start < prior.start {
            prior.start
        } else {
            prior.start + prior_inserted
        }
    } else {
        (incoming.end as isize + prior.delta()).max(new_start as isize) as usize
    };
    ByteEdit::new(new_start, new_end.max(new_start), incoming.text.clone())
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

/// Bounded ring log of committed revisions for one text buffer on the host.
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
    pub fn push(
        &mut self,
        origin_client: ClientId,
        edits: Vec<ByteEdit>,
        inverse: Vec<ByteEdit>,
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
        });
        rev
    }

    /// Return all committed revisions strictly newer than `since_rev`, or `None`
    /// if `since_rev` has fallen off the ring buffer (caller must send snapshot).
    pub fn deltas_since(&self, since_rev: u64) -> Option<Vec<&CommittedRevision>> {
        if since_rev > self.current_rev || since_rev < self.oldest_base_rev() {
            return None;
        }
        if since_rev == self.current_rev {
            return Some(Vec::new());
        }
        Some(self.entries.iter().filter(|e| e.rev > since_rev).collect())
    }

    /// Rebase `incoming` edits authored against `base_rev` forward to
    /// `self.current_rev`. Returns `None` if `base_rev` is too old (resync needed).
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
            for prior_edit in &prior_rev.edits {
                cur = cur
                    .iter()
                    .map(|e| {
                        transform_edit(e, prior_edit, incoming_client, prior_rev.origin_client)
                    })
                    .collect();
            }
        }
        Some(cur)
    }

    /// Compute a selective undo edit batch for `target_client`: finds the most
    /// recent non-undone revision authored by `target_client`, marks it undone,
    /// and rebases its inverse edits forward through every subsequent revision.
    pub fn prepare_selective_undo(&mut self, target_client: ClientId) -> Option<Vec<ByteEdit>> {
        let idx = self
            .entries
            .iter()
            .rposition(|e| e.origin_client == target_client && !e.undone)?;
        let target_rev = self.entries[idx].rev;
        let mut inverse = self.entries[idx].inverse.clone();
        self.entries[idx].undone = true;
        for later in self.entries.iter().filter(|e| e.rev > target_rev) {
            for later_edit in &later.edits {
                inverse = inverse
                    .iter()
                    .map(|e| transform_edit(e, later_edit, target_client, later.origin_client))
                    .collect();
            }
        }
        Some(inverse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_inserts_at_same_offset_converge_deterministically() {
        // Host (client 0) inserts "A" at 0; Client 1 inserts "B" at 0 concurrently.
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

        // Now verify client-side convergence: client applied "B" locally first,
        // then received host's "A" (client 0) and transformed its own "B" vs "A".
        let mut client_doc = "hello".to_string();
        apply_edits_to_string(&mut client_doc, &[client_edit]);
        assert_eq!(client_doc, "Bhello");
        let host_vs_client = transform_edit(&host_edit, &ByteEdit::new(0, 0, "B"), 0, 1);
        apply_edits_to_string(&mut client_doc, &[host_vs_client]);
        assert_eq!(client_doc, host_doc);
    }

    #[test]
    fn disjoint_and_overlapping_edits_rebase_cleanly() {
        let mut doc = "0123456789".to_string();
        let mut log = RevisionLog::new(0);

        // Client 1 replaces "12" with "ABCDE" (+3 bytes).
        let (a1, i1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(1, 3, "ABCDE")]);
        log.push(1, a1, i1);
        assert_eq!(doc, "0ABCDE3456789");

        // Client 2 (at base_rev 0) deletes "78" (bytes 7..9) -> should shift to 10..12.
        let rebased = log.rebase_edits(0, &[ByteEdit::new(7, 9, "")], 2).unwrap();
        assert_eq!(rebased, vec![ByteEdit::new(10, 12, "")]);
        let (a2, i2) = apply_edits_to_string(&mut doc, &rebased);
        log.push(2, a2, i2);
        assert_eq!(doc, "0ABCDE34569");
    }

    #[test]
    fn selective_undo_undoes_only_target_client() {
        let mut doc = "hello world".to_string();
        let mut log = RevisionLog::new(0);

        // Client 1 appends "!" at end.
        let (a1, i1) = apply_edits_to_string(&mut doc, &[ByteEdit::new(11, 11, "!")]);
        log.push(1, a1, i1);
        // Host inserts "oh " at start.
        let (a2, i2) = apply_edits_to_string(&mut doc, &[ByteEdit::new(0, 0, "oh ")]);
        log.push(0, a2, i2);
        assert_eq!(doc, "oh hello world!");

        // Client 1 presses undo: only "!" should disappear, keeping host's "oh ".
        let undo_edits = log.prepare_selective_undo(1).unwrap();
        let (a3, i3) = apply_edits_to_string(&mut doc, &undo_edits);
        log.push(1, a3, i3);
        assert_eq!(doc, "oh hello world");
    }

    #[test]
    fn crlf_and_multibyte_utf8_clamping() {
        let mut doc = "café\r\nline2".to_string();
        // Byte 4 is mid-codepoint inside 'é' (bytes 3..5); clamping floors to 3.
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
}
