#![no_main]

use libfuzzer_sys::fuzz_target;
use multiplexer_protocol::{
    BIN_TAG_DEFLATE_JSON, ClientMsg, EncodedWsFrame, PairExchangeRequest, PairExchangeResponse,
    ServerMsg, SessionInfo, UploadResponse, decode_binary_frame, encode_binary_frame,
    encode_server_frame, inflate_json_payload,
};

/// Bounded inflate cap so adversarial deflate streams cannot OOM the fuzzer.
const FUZZ_MAX_INFLATE_BYTES: usize = 64 * 1024;

fuzz_target!(|data: &[u8]| {
    // 1. Binary frame framing round-trip + deflated JSON decoding.
    if let Ok((tag, buf_id, payload)) = decode_binary_frame(data) {
        let reencoded = encode_binary_frame(tag, buf_id, payload);
        assert_eq!(reencoded.as_slice(), data);

        if tag == BIN_TAG_DEFLATE_JSON
            && let Ok(json) = inflate_json_payload(payload, FUZZ_MAX_INFLATE_BYTES)
        {
            let _ = serde_json::from_str::<ServerMsg>(&json);
            let _ = serde_json::from_str::<ClientMsg>(&json);
        }
    }

    // 2. Direct raw deflate inflate on arbitrary bytes (zip-bomb / corrupt stream resilience).
    if let Ok(json) = inflate_json_payload(data, FUZZ_MAX_INFLATE_BYTES) {
        assert!(json.len() <= FUZZ_MAX_INFLATE_BYTES);
        let _ = serde_json::from_str::<ServerMsg>(&json);
    }

    // 3. ClientMsg JSON deserialization + serialization round-trip.
    if let Ok(msg) = serde_json::from_slice::<ClientMsg>(data) {
        let serialized = serde_json::to_string(&msg).expect("ClientMsg must re-serialize");
        let reparsed: ClientMsg =
            serde_json::from_str(&serialized).expect("re-serialized ClientMsg must parse");
        assert_eq!(reparsed, msg);
    }

    // 4. ServerMsg JSON deserialization + encode_server_frame (plain & deflate) round-trip.
    if let Ok(msg) = serde_json::from_slice::<ServerMsg>(data) {
        for allow_deflate in [false, true] {
            let frame =
                encode_server_frame(&msg, allow_deflate).expect("ServerMsg must encode cleanly");
            match frame {
                EncodedWsFrame::Text(json) => {
                    let reparsed: ServerMsg =
                        serde_json::from_str(&json).expect("encoded ServerMsg text must parse");
                    assert_eq!(reparsed, msg);
                }
                EncodedWsFrame::Binary(bytes) => {
                    let (tag, buf_id, payload) =
                        decode_binary_frame(&bytes).expect("encoded binary frame must decode");
                    assert_eq!(tag, BIN_TAG_DEFLATE_JSON);
                    assert_eq!(buf_id, 0);
                    let json = inflate_json_payload(payload, 4 << 20)
                        .expect("deflated ServerMsg must inflate");
                    let reparsed: ServerMsg =
                        serde_json::from_str(&json).expect("inflated ServerMsg must parse");
                    assert_eq!(reparsed, msg);
                }
            }
        }
    }

    // 5. HTTP JSON envelope types round-trip.
    if let Ok(info) = serde_json::from_slice::<SessionInfo>(data) {
        let s = serde_json::to_string(&info).expect("SessionInfo must serialize");
        let reparsed: SessionInfo = serde_json::from_str(&s).expect("SessionInfo must reparse");
        assert_eq!(reparsed, info);
    }
    if let Ok(req) = serde_json::from_slice::<PairExchangeRequest>(data) {
        let s = serde_json::to_string(&req).expect("PairExchangeRequest must serialize");
        let reparsed: PairExchangeRequest =
            serde_json::from_str(&s).expect("PairExchangeRequest must reparse");
        assert_eq!(reparsed, req);
    }
    if let Ok(resp) = serde_json::from_slice::<PairExchangeResponse>(data) {
        let s = serde_json::to_string(&resp).expect("PairExchangeResponse must serialize");
        let reparsed: PairExchangeResponse =
            serde_json::from_str(&s).expect("PairExchangeResponse must reparse");
        assert_eq!(reparsed, resp);
    }
    if let Ok(up) = serde_json::from_slice::<UploadResponse>(data) {
        let s = serde_json::to_string(&up).expect("UploadResponse must serialize");
        let reparsed: UploadResponse =
            serde_json::from_str(&s).expect("UploadResponse must reparse");
        assert_eq!(reparsed, up);
    }
});
