#![no_main]

use libfuzzer_sys::fuzz_target;
use net::dns;

fuzz_target!(|data: &[u8]| {
    if data.len() > 8192 {
        return;
    }

    // 1. Direct name decoder at start and standard DNS header boundary.
    let _ = dns::dns_read_name(data, 0);
    if data.len() >= 12 {
        let _ = dns::dns_read_name(data, 12);
    }

    // 2. Answer section parser across all supported RR types + arbitrary qtype.
    for qtype in [1u16, 2, 5, 15, 16, 28, 33] {
        let _ = dns::dns_parse_answers(data, qtype);
    }
    if data.len() >= 2 {
        let qtype = u16::from_be_bytes([data[0], data[1]]);
        let _ = dns::dns_parse_answers(data, qtype);
    }

    // 3. `/etc/resolv.conf` parser on UTF-8 slices.
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = dns::parse_resolv_conf_nameservers(text);
    }
});
