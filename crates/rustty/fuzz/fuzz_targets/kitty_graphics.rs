#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::base64;
use rustty::{KittyGraphicsCommand, KittyGraphicsStore};

#[derive(Arbitrary, Debug)]
enum KittyOp {
    RawApc {
        payload: Vec<u8>,
        cursor_row: u16,
        cursor_col: u16,
        is_alt: bool,
        evicted_base: u16,
    },
    PrefixedG {
        header_and_body: Vec<u8>,
        cursor_row: u16,
        cursor_col: u16,
        is_alt: bool,
        evicted_base: u16,
    },
    Clear,
}

fuzz_target!(|ops: Vec<KittyOp>| {
    let mut store = KittyGraphicsStore::new();

    for op in ops.into_iter().take(64) {
        match op {
            KittyOp::RawApc {
                payload,
                cursor_row,
                cursor_col,
                is_alt,
                evicted_base,
            } => {
                let slice = &payload[..payload.len().min(4096)];
                if let Some(cmd) = KittyGraphicsCommand::parse(slice) {
                    let _ = store.process_on_screen(
                        cmd,
                        cursor_row as usize,
                        cursor_col as usize,
                        is_alt,
                        evicted_base as usize,
                    );
                }
            }
            KittyOp::PrefixedG {
                header_and_body,
                cursor_row,
                cursor_col,
                is_alt,
                evicted_base,
            } => {
                let mut apc = Vec::with_capacity(header_and_body.len().min(4096) + 1);
                apc.push(b'G');
                apc.extend_from_slice(&header_and_body[..header_and_body.len().min(4096)]);
                if let Some(cmd) = KittyGraphicsCommand::parse(&apc) {
                    let _ = store.process_on_screen(
                        cmd,
                        cursor_row as usize,
                        cursor_col as usize,
                        is_alt,
                        evicted_base as usize,
                    );
                }
            }
            KittyOp::Clear => {
                store.clear();
                assert!(store.images.is_empty());
                assert!(store.placements.is_empty());
            }
        }
    }

    // Exercise base64 round-trip on the decoded images stored.
    for img in store.images.values().take(8) {
        let data = &img.data[..img.data.len().min(1024)];
        let encoded = base64::encode(data);
        let decoded = base64::decode(encoded.as_bytes()).expect("encoded base64 must decode");
        assert_eq!(decoded.as_slice(), data);
    }
});
