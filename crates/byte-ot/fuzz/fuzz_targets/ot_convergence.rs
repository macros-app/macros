#![no_main]

use arbitrary::Arbitrary;
use byte_ot::{
    ByteEdit, ClientId, RevisionLog, apply_edits_to_string, clamp_char_boundary, transform_batch,
    transform_edit, transform_pos,
};
use libfuzzer_sys::fuzz_target;

const MAX_DOC_BYTES: usize = 512;
const MAX_EDIT_TEXT: usize = 64;

#[derive(Debug, Arbitrary)]
struct RawEditSpec {
    start_hint: u16,
    end_hint: u16,
    text: String,
}

#[derive(Debug, Arbitrary)]
enum SessionOp {
    Edit {
        client: u8,
        /// How many revisions behind `current_rev` the client authored this edit against.
        staleness: u8,
        edits: Vec<RawEditSpec>,
    },
    SelectiveUndo {
        client: u8,
    },
    FullReplace {
        client: u8,
        new_doc: String,
    },
}

#[derive(Debug, Arbitrary)]
struct ConvergenceInput {
    base_doc: String,
    client_a: u8,
    client_b: u8,
    batch_a: Vec<RawEditSpec>,
    batch_b: Vec<RawEditSpec>,
    session_ops: Vec<SessionOp>,
    cursor_a: u16,
    cursor_b: u16,
}

fn truncate_utf8(mut s: String, max_bytes: usize) -> String {
    if s.len() > max_bytes {
        let cut = clamp_char_boundary(&s, max_bytes);
        s.truncate(cut);
    }
    s
}

/// Build a valid char-boundary-aligned `ByteEdit` against `doc`.
fn build_valid_edit(doc: &str, spec: &RawEditSpec) -> ByteEdit {
    let len = doc.len();
    let s = if len == 0 {
        0
    } else {
        clamp_char_boundary(doc, (spec.start_hint as usize) % (len + 1))
    };
    let e = if len == 0 {
        0
    } else {
        clamp_char_boundary(doc, (spec.end_hint as usize) % (len + 1))
    };
    let (start, end) = if s <= e { (s, e) } else { (e, s) };
    let text = truncate_utf8(spec.text.clone(), MAX_EDIT_TEXT);
    ByteEdit::new(start, end, text)
}

/// Build a sequential batch of valid edits against `base` (each edit applies to the
/// document state produced by the preceding edit in the batch).
fn build_valid_batch(base: &str, specs: &[RawEditSpec], max_edits: usize) -> Vec<ByteEdit> {
    let mut cur = base.to_string();
    let mut out = Vec::new();
    for spec in specs.iter().take(max_edits) {
        if cur.len() > MAX_DOC_BYTES {
            break;
        }
        let ed = build_valid_edit(&cur, spec);
        let (applied, inverse) = apply_edits_to_string(&mut cur, std::slice::from_ref(&ed));
        // Exact inverse invariant on every single edit.
        let mut check = cur.clone();
        let mut before = cur.clone();
        apply_edits_to_string(&mut before, &inverse);
        apply_edits_to_string(&mut before, &applied);
        assert_eq!(before, check);
        check.clear();
        out.push(ed);
    }
    out
}

fuzz_target!(|input: ConvergenceInput| {
    let base = truncate_utf8(input.base_doc, MAX_DOC_BYTES);
    let ca: ClientId = u64::from(input.client_a);
    let cb: ClientId = if input.client_b == input.client_a {
        ca + 1
    } else {
        u64::from(input.client_b)
    };

    // 1. Single-edit TP1 convergence + cursor monotonicity.
    if let (Some(sa), Some(sb)) = (input.batch_a.first(), input.batch_b.first()) {
        let ea = build_valid_edit(&base, sa);
        let eb = build_valid_edit(&base, sb);

        let a_after_b = transform_edit(&ea, &eb, ca, cb);
        let b_after_a = transform_edit(&eb, &ea, cb, ca);

        let mut doc_ab = base.clone();
        let (applied_ab, inv_ab) = apply_edits_to_string(&mut doc_ab, &[ea.clone(), b_after_a]);

        let mut doc_ba = base.clone();
        let (applied_ba, inv_ba) = apply_edits_to_string(&mut doc_ba, &[eb.clone(), a_after_b]);

        assert_eq!(
            doc_ab, doc_ba,
            "single-edit TP1 diverged for base={base:?}, ea={ea:?}, eb={eb:?}, ca={ca}, cb={cb}"
        );

        // Exact inverse restoration for both paths.
        let mut undo_ab = doc_ab.clone();
        apply_edits_to_string(&mut undo_ab, &inv_ab);
        assert_eq!(undo_ab, base);

        let mut undo_ba = doc_ba.clone();
        apply_edits_to_string(&mut undo_ba, &inv_ba);
        assert_eq!(undo_ba, base);

        // Re-applying applied edits reproduces the exact document.
        apply_edits_to_string(&mut undo_ab, &applied_ab);
        assert_eq!(undo_ab, doc_ab);
        apply_edits_to_string(&mut undo_ba, &applied_ba);
        assert_eq!(undo_ba, doc_ba);

        // Cursor shifting monotonicity.
        let p1 = (input.cursor_a as usize).min(base.len());
        let p2 = (input.cursor_b as usize).min(base.len());
        let (lo, hi) = if p1 <= p2 { (p1, p2) } else { (p2, p1) };
        for bias_right in [false, true] {
            let t_lo = transform_pos(lo, &ea, bias_right);
            let t_hi = transform_pos(hi, &ea, bias_right);
            assert!(t_lo <= t_hi, "transform_pos violated monotonicity");
        }
    }

    // 2. Multi-edit batch TP1 convergence (`transform_batch`).
    let ba = build_valid_batch(&base, &input.batch_a, 4);
    let bb = build_valid_batch(&base, &input.batch_b, 4);
    if !ba.is_empty() && !bb.is_empty() {
        let (ba_after_bb, bb_after_ba) = transform_batch(&ba, &bb, ca, cb);

        let mut doc_ab = base.clone();
        apply_edits_to_string(&mut doc_ab, &ba);
        apply_edits_to_string(&mut doc_ab, &bb_after_ba);

        let mut doc_ba = base.clone();
        apply_edits_to_string(&mut doc_ba, &bb);
        apply_edits_to_string(&mut doc_ba, &ba_after_bb);

        assert_eq!(
            doc_ab, doc_ba,
            "batch TP1 diverged for base={base:?}, ba={ba:?}, bb={bb:?}, ca={ca}, cb={cb}"
        );
    }

    // 3. Multi-client RevisionLog simulation: stale rebasing, selective undo,
    //    full-replace barriers, and `deltas_since` replay convergence.
    let mut host_doc = base.clone();
    let mut log = RevisionLog::new(0);
    // Keep snapshots indexed by revision to synthesize valid edits against stale revisions
    // and verify `deltas_since` replay reproduces `host_doc`.
    let mut snapshots: Vec<(u64, String)> = vec![(0, base)];

    for op in input.session_ops.iter().take(24) {
        if host_doc.len() > MAX_DOC_BYTES * 2 {
            break;
        }
        match op {
            SessionOp::Edit {
                client,
                staleness,
                edits,
            } => {
                let cid = u64::from(*client % 4);
                let cur_rev = log.current_rev();
                let base_rev = cur_rev.saturating_sub(u64::from(*staleness % 6));
                let base_snap = snapshots
                    .iter()
                    .rev()
                    .find(|(r, _)| *r == base_rev)
                    .map(|(_, s)| s.as_str())
                    .unwrap_or(host_doc.as_str());

                let batch = build_valid_batch(base_snap, edits, 3);
                if batch.is_empty() {
                    continue;
                }

                if let Some(rebased) = log.rebase_edits(base_rev, &batch, cid) {
                    let (applied, inverse) = apply_edits_to_string(&mut host_doc, &rebased);
                    let rev = log.push(cid, applied, inverse);
                    snapshots.push((rev, host_doc.clone()));
                }
            }
            SessionOp::SelectiveUndo { client } => {
                let cid = u64::from(*client % 4);
                if let Some(undo_edits) = log.prepare_selective_undo(cid) {
                    let (applied, inverse) = apply_edits_to_string(&mut host_doc, &undo_edits);
                    let rev = log.push_undo(cid, applied, inverse);
                    snapshots.push((rev, host_doc.clone()));
                }
            }
            SessionOp::FullReplace { client, new_doc } => {
                let cid = u64::from(*client % 4);
                host_doc = truncate_utf8(new_doc.clone(), MAX_DOC_BYTES);
                let rev = log.push_full_replace(cid);
                snapshots.push((rev, host_doc.clone()));
            }
        }
    }

    // Verify `deltas_since` replay from every retained snapshot matches `host_doc`.
    for (rev, snap) in &snapshots {
        if let Some(deltas) = log.deltas_since(*rev) {
            let mut replayed = snap.clone();
            for d in deltas {
                apply_edits_to_string(&mut replayed, &d.edits);
            }
            assert_eq!(
                replayed, host_doc,
                "deltas_since({rev}) replay diverged from host_doc"
            );
        }
    }
});
