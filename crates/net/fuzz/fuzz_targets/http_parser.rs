#![no_main]

use std::io::{self, Cursor, Read};

use libfuzzer_sys::fuzz_target;
use net::http;

/// Reader wrapper that delivers small chunks (1..=5 bytes) per `read()` call to
/// stress-test streaming header and chunked-transfer boundaries.
struct TrickleReader {
    data: Vec<u8>,
    pos: usize,
    step: usize,
}

impl Read for TrickleReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() || buf.is_empty() {
            return Ok(0);
        }
        self.step = (self.step % 5) + 1;
        let n = self.step.min(buf.len()).min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }

    // 1. URL & redirect parsing on UTF-8 inputs.
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(parsed) = http::parse_url(text) {
            let _ = http::resolve_redirect(&parsed, text);
            if let Some((a, b)) = text.split_once('\n') {
                if let Ok(resolved) = http::resolve_redirect(&parsed, b) {
                    let _ = http::parse_url(&resolved);
                }
                let _ = http::parse_url(a);
            }
        }
        if let Ok(base) = http::parse_url("https://example.com:8443/dir/page?q=1") {
            let _ = http::resolve_redirect(&base, text);
        }
    }

    // 2. Full HTTP/1.1 response + chunked + gzip streaming decoder (bulk read).
    for method in ["GET", "HEAD"] {
        if let Ok(resp) = http::read_response(method, Cursor::new(data.to_vec())) {
            let mut body = Vec::new();
            // Cap decompressed body reads at 64 KiB to prevent gzip bombs from OOMing.
            let _ = resp.into_reader().take(64 * 1024).read_to_end(&mut body);
        }
    }

    // 3. Same HTTP/1.1 response parser via trickle reads (1..=5 bytes at a time).
    if let Ok(resp) = http::read_response(
        "GET",
        TrickleReader {
            data: data.to_vec(),
            pos: 0,
            step: 0,
        },
    ) {
        let mut body = Vec::new();
        let _ = resp.into_reader().take(64 * 1024).read_to_end(&mut body);
    }
});
