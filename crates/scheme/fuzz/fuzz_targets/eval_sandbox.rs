#![no_main]

use libfuzzer_sys::fuzz_target;
use macros_scheme::{Engine, JITTieringConfig, SandboxCapabilities, SandboxConfig, SchemeValue};

fuzz_target!(|data: &[u8]| {
    if data.len() > 4096 {
        return;
    }

    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };

    // Strict sandbox: bounded steps, bounded heap, bounded recursion, zero host capabilities.
    let sandbox = SandboxConfig::strict(5_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
    let mut engine = Engine::with_config(sandbox, JITTieringConfig::DISABLED);

    if let Err(err) = engine.eval_named(src, "fuzz.scm") {
        // Also exercise diagnostic formatting on every error variant.
        let _ = engine.format_error(&err);
    }

    // Engine must remain alive and uncorrupted after any error or sandbox trip.
    let ok = engine.eval("42");
    assert_eq!(ok.ok(), Some(SchemeValue::Int(42)));
});
