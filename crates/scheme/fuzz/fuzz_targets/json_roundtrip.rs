#![no_main]

use libfuzzer_sys::fuzz_target;
use macros_scheme::SandboxConfig;
use macros_scheme::stdlib::json::{parse_json, stringify_json};

fuzz_target!(|data: &[u8]| {
    if data.len() > 8192 {
        return;
    }

    let Ok(s) = std::str::from_utf8(data) else {
        return;
    };

    // Exercise SandboxConfig JSON deserialization as well.
    let _ = SandboxConfig::from_json(s);

    if let Ok(val) = parse_json(s) {
        let compact = stringify_json(&val, false);
        let pretty = stringify_json(&val, true);

        // Any parsed JSON value (except non-finite floats that can't exist in JSON)
        // must round-trip cleanly through stringify -> parse.
        let reparsed_compact = parse_json(&compact);
        assert!(
            reparsed_compact.is_ok(),
            "compact JSON round-trip failed for input {s:?} -> {compact:?}: {reparsed_compact:?}"
        );
        let reparsed_pretty = parse_json(&pretty);
        assert!(
            reparsed_pretty.is_ok(),
            "pretty JSON round-trip failed for input {s:?} -> {pretty:?}: {reparsed_pretty:?}"
        );
    }
});
