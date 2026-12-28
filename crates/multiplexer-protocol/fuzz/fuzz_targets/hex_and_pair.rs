#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use libfuzzer_sys::fuzz_target;
use multiplexer_protocol::{
    DecodedHexMutation, HexMutation, TerminalResizePolicy, format_pair_uri, parse_pair_uri,
    parse_transient_switch,
};

#[derive(Debug, Arbitrary)]
enum FuzzHexOp {
    Overwrite { offset: u16, bytes: Vec<u8> },
    Insert { offset: u16, bytes: Vec<u8> },
    Delete { offset: u16, len: u16 },
}

#[derive(Debug, Arbitrary)]
struct FuzzHexSession {
    initial: Vec<u8>,
    ops: Vec<FuzzHexOp>,
}

const MAX_HEX_EDIT: usize = 256;
const MAX_HEX_BUF: usize = 4096;

fuzz_target!(|data: &[u8]| {
    // 1. Arbitrary UTF-8 string helpers: pair URIs, transient switch prefixes, resize policy.
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = parse_transient_switch(s);
        let _ = TerminalResizePolicy::parse(s);

        if let Ok(parsed) = parse_pair_uri(s) {
            assert!(!parsed.authority.is_empty());
            assert!(!parsed.code.is_empty());
            let base = parsed.base_url();
            assert!(base.starts_with("https://"));
            let alias = parsed.default_alias();
            assert!(!alias.is_empty());

            // Re-formatting a parsed URI should produce a valid `macros+pair://` string.
            let formatted = format_pair_uri(
                &parsed.authority,
                &parsed.code,
                parsed.fingerprint.as_deref(),
            );
            assert!(formatted.starts_with("macros+pair://"));
            let reparsed =
                parse_pair_uri(&formatted).expect("format_pair_uri output must parse back");
            assert_eq!(reparsed.authority, parsed.authority);
            assert_eq!(reparsed.code, parsed.code);
            assert_eq!(reparsed.fingerprint, parsed.fingerprint);
        }
    }

    // 2. Raw JSON HexMutation deserialization + decode_checked + apply_to_vec.
    if let Ok(mutation) = serde_json::from_slice::<HexMutation>(data)
        && let Ok(decoded) = mutation.decode_checked(MAX_HEX_EDIT)
    {
        let mut buf = vec![0xAAu8; 32];
        decoded.apply_to_vec(&mut buf);
    }

    // 3. Structured HexMutation sequence verifying decode_checked + apply_to_vec postconditions.
    let mut u = Unstructured::new(data);
    if let Ok(session) = FuzzHexSession::arbitrary(&mut u) {
        let mut buf = session.initial;
        buf.truncate(MAX_HEX_BUF);

        for op in session.ops.into_iter().take(16) {
            if buf.len() > MAX_HEX_BUF {
                break;
            }
            let wire = match op {
                FuzzHexOp::Overwrite { offset, mut bytes } => {
                    bytes.truncate(MAX_HEX_EDIT);
                    HexMutation::Overwrite {
                        offset: offset as usize,
                        bytes_b64: B64.encode(&bytes),
                    }
                }
                FuzzHexOp::Insert { offset, mut bytes } => {
                    bytes.truncate(MAX_HEX_EDIT);
                    HexMutation::Insert {
                        offset: offset as usize,
                        bytes_b64: B64.encode(&bytes),
                    }
                }
                FuzzHexOp::Delete { offset, len } => HexMutation::Delete {
                    offset: offset as usize,
                    len: len as usize,
                },
            };

            let json = serde_json::to_string(&wire).expect("HexMutation must serialize");
            let parsed: HexMutation =
                serde_json::from_str(&json).expect("HexMutation must reparse");
            assert_eq!(parsed, wire);

            let decoded = parsed
                .decode_checked(MAX_HEX_EDIT)
                .expect("bounded base64 HexMutation must decode");

            let prev_len = buf.len();
            decoded.apply_to_vec(&mut buf);

            match &decoded {
                DecodedHexMutation::Overwrite { offset, bytes } => {
                    let start = (*offset).min(prev_len);
                    let expected_len = prev_len.max(start + bytes.len());
                    assert_eq!(buf.len(), expected_len);
                    assert_eq!(&buf[start..start + bytes.len()], bytes.as_slice());
                }
                DecodedHexMutation::Insert { offset, bytes } => {
                    let pos = (*offset).min(prev_len);
                    assert_eq!(buf.len(), prev_len + bytes.len());
                    assert_eq!(&buf[pos..pos + bytes.len()], bytes.as_slice());
                }
                DecodedHexMutation::Delete { offset, len } => {
                    let start = (*offset).min(prev_len);
                    let removed = (*len).min(prev_len - start);
                    assert_eq!(buf.len(), prev_len - removed);
                }
            }
        }
    }
});
