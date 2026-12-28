#![no_main]

use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use libfuzzer_sys::fuzz_target;
use tailnet::acme;
use tailnet::control::{MapResponse, NetmapState, decode_key32};

fn apply_map_json(bytes: &[u8]) {
    if let Ok(resp) = serde_json::from_slice::<MapResponse>(bytes) {
        let mut state = NetmapState::default();
        state.apply(resp.clone());
        // Apply a second time to exercise incremental update/patch paths.
        state.apply(resp);
        let _ = state.primary_cert_domain();
        let _ = state.self_owner();
        let _ = state.whois_by_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)), 443);
        let _ = state.whois_by_ip(IpAddr::V6(Ipv6Addr::LOCALHOST), 443);
        let _ = state.peer_owns_ip(&[0x11; 32], IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)));
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 32_768 {
        return;
    }

    // 1. Direct MapResponse JSON parsing & NetmapState updates.
    apply_map_json(data);

    // 2. Zstd-compressed MapResponse path (bounded to 64 KiB).
    if let Ok(dec) = ruzstd::decoding::StreamingDecoder::new(Cursor::new(data)) {
        let mut out = Vec::new();
        if dec.take(64 * 1024).read_to_end(&mut out).is_ok() && !out.is_empty() {
            apply_map_json(&out);
        }
    }

    // 3. Key decoding & PEM certificate parsing on UTF-8 inputs.
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = decode_key32(text);
        let _ = acme::certified_key_from_pem(text, text);
    }
});
