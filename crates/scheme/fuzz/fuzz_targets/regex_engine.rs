#![no_main]

use libfuzzer_sys::fuzz_target;
use macros_scheme::stdlib::regex::Regex;

fuzz_target!(|data: &[u8]| {
    if data.len() > 1024 {
        return;
    }

    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };

    // Split into (pattern, text, replacement) on NUL bytes (or newline fallback).
    let mut parts = s.splitn(3, '\0');
    let pattern = parts.next().unwrap_or("");
    let text = parts.next().unwrap_or(pattern);
    let replacement = parts.next().unwrap_or("$0");

    if let Ok(re) = Regex::compile(pattern) {
        let _ = re.is_match(text);
        let _ = re.find(text);
        let _ = re.find_all(text);
        let _ = re.replace_first(text, replacement);
        let _ = re.replace_all(text, replacement);
        let _ = re.split(text);
    }
});
