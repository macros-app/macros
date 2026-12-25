//! Markers: positions that move with edits.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        markers, snapshot, ..
    } = ctx;
    reg.section(Section::Markers);
    // --- Markers (positions that move with edits) -------------------------
    {
        // `(make-marker pos)` → a marker id (allocated synchronously).
        let m = markers.clone();
        reg.register_fn("make-marker", move |Pos(pos): Pos| -> usize {
            lock_recover(&m).alloc(pos) as usize
        });
    }
    {
        // `(make-buffer-marker pos)` → a marker id bound to the current buffer.
        // A plain marker is dropped when another buffer becomes active; this
        // one parks at its last position and resumes tracking edits when its
        // buffer is active again (Emacs markers always remember their buffer).
        // Point registers (`C-x r SPC`) use these.
        let m = markers.clone();
        let shared = snapshot.clone();
        reg.register_fn("make-buffer-marker", move |Pos(pos): Pos| -> usize {
            let mut store = lock_recover(&m);
            let id = store.alloc(pos);
            store.owners.insert(id, shared.load().name.clone());
            id as usize
        });
    }
    {
        // `(marker-position id)` → its current byte position, or -1.
        let m = markers.clone();
        reg.register_fn("marker-position", move |NonNeg64(id): NonNeg64| -> isize {
            lock_recover(&m).position(id).map_or(-1, |p| p as isize)
        });
    }
    {
        let m = markers.clone();
        reg.register_fn("set-marker", move |NonNeg64(id): NonNeg64, Pos(pos): Pos| {
            let mut store = lock_recover(&m);
            // Update only an existing marker (parked stays parked); never
            // fabricate an unallocated id that would collide with `alloc`.
            if let Some(p) = store.parked.get_mut(&id) {
                *p = pos;
            } else if let Some(p) = store.positions.get_mut(&id) {
                *p = pos;
            }
        });
    }
    {
        let m = markers.clone();
        reg.register_fn("delete-marker", move |NonNeg64(id): NonNeg64| {
            lock_recover(&m).remove(id);
        });
    }
}
