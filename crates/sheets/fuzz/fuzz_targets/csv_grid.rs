#![no_main]

use libfuzzer_sys::fuzz_target;
use sheets::grid::write;
use sheets::{Dialect, Sidecar};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }

    // 1. Sniff & parse arbitrary bytes as CSV and as hinted TSV.
    let mut wb = sheets::open_csv(data.to_vec());
    let rows = wb.used_rows(0);
    let cols = wb.used_cols(0);

    // Exercise type inference and cell reads.
    wb.infer_types(0);
    for r in 0..rows.min(16) {
        for c in 0..cols.min(16) {
            let _ = wb.cell(0, r, c);
        }
    }

    // 2. Clean save round-trip must never panic and must re-parse cleanly.
    let saved = write::to_bytes(&wb);
    let reparsed = sheets::open_csv(saved);
    assert_eq!(reparsed.used_rows(0), wb.used_rows(0));

    // 3. Re-serialize under an alternate dialect (save-as TSV) & unencodable check.
    let tsv = Dialect::default().with_delimiter(b'\t');
    let _ = write::unencodable(&wb, &tsv);
    let as_tsv = write::to_bytes_with_dialect(&wb, &tsv);
    let _ = sheets::open_csv_with_hint(as_tsv, Some("tsv"));

    // 4. Exercise editing, sorting, undo/redo, and compaction.
    if cols > 0 && rows > 1 {
        let _ = wb.sort_by_column(0, 0, false, wb.header(0));
        let _ = wb.undo();
        let _ = wb.redo();
    }
    if rows > 0 && cols > 0 {
        let _ = wb.set_cell(0, 0, 0, "edited,value\"quote");
        let _ = write::to_bytes(&wb);
        let _ = wb.undo();
    }
    wb.compact();

    // 5. Sidecar JSON deserialization on arbitrary UTF-8 bytes.
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = serde_json::from_str::<Sidecar>(s);
    }
});
