#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use tailnet::dataplane::{derp_read_frame, derp_write_frame};
use tailnet::http::{parse_endpoint, read_http_head_exact, read_http_response};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }

    // 1. DERP v2 frame reader on arbitrary bytes + write/read round-trip.
    let mut cur = Cursor::new(data);
    let _ = derp_read_frame(&mut cur);

    let ftype = data.first().copied().unwrap_or(0);
    let payload = &data[..data.len().min(2048)];
    let mut wire = Vec::new();
    derp_write_frame(&mut wire, ftype, payload).expect("derp_write_frame");
    let (rt_type, rt_payload) =
        derp_read_frame(&mut Cursor::new(&wire)).expect("derp_read_frame roundtrip");
    assert_eq!(rt_type, ftype);
    assert_eq!(rt_payload.as_slice(), payload);

    // 2. Endpoint URL parser on UTF-8 slices.
    if let Ok(text) = std::str::from_utf8(data)
        && let Ok(ep) = parse_endpoint(text)
    {
        let _ = ep.host_bracketed();
        let _ = ep.host_header();
        let _ = ep.default_alias();
    }

    // 3. Exact HTTP 101 upgrade header reader (bounded to 8 KiB).
    let mut head_cur = Cursor::new(data);
    let _ = read_http_head_exact(&mut head_cur, 8192);

    // 4. Bounded HTTP/1.1 response + chunked transfer body reader.
    for method in ["GET", "HEAD"] {
        let mut resp_cur = Cursor::new(data);
        let _ = read_http_response(method, &mut resp_cur, 64 * 1024);
    }
});
