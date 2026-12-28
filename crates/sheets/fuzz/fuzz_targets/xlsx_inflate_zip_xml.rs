#![no_main]

use libfuzzer_sys::fuzz_target;
use sheets::xlsx::{deflate, inflate, xml, zip};

fuzz_target!(|data: &[u8]| {
    // Cap input size so libFuzzer stays fast and avoids multi-megabyte allocations.
    if data.len() > 32_768 {
        return;
    }

    // 1. Raw DEFLATE inflate on arbitrary bytes (strict 64 KiB output cap).
    let _ = inflate::inflate(data, 64 * 1024);

    // 2. DEFLATE -> INFLATE round-trip must always reproduce exact input bytes.
    let compressed = deflate::deflate(data);
    let roundtrip = inflate::inflate(&compressed, data.len().saturating_add(64))
        .expect("deflate output must inflate cleanly");
    assert_eq!(roundtrip.as_slice(), data);

    // 3. Raw ZIP archive reader: open and read up to 16 entries (bounded output).
    if let Ok(archive) = zip::Archive::open(data) {
        for entry in archive.entries.iter().take(16) {
            let _ = archive.read(entry);
        }
    }

    // 4. Raw XML pull tokenizer + attribute decoding.
    if let Ok(mut reader) = xml::Reader::new(data) {
        let mut events = 0usize;
        while events < 4096 {
            match reader.next() {
                Ok(Some(xml::Event::Start(tag))) => for (_k, _v) in tag.attrs() {},
                Ok(Some(xml::Event::End(_))) | Ok(Some(xml::Event::Text(_))) => {}
                Ok(None) | Err(_) => break,
            }
            events += 1;
        }
    }

    // 5. Full `.xlsx` package reader.
    let _ = sheets::read_xlsx(data);
});
