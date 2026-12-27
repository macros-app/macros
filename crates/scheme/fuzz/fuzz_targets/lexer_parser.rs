#![no_main]

use libfuzzer_sys::fuzz_target;
use macros_scheme::frontend::lexer::Lexer;
use macros_scheme::frontend::parser::Parser;

fuzz_target!(|data: &[u8]| {
    // Cap input size to avoid O(n) allocation overhead on multi-megabyte inputs.
    if data.len() > 8192 {
        return;
    }

    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };

    let _ = Lexer::new(src, "fuzz.scm").tokenize();
    let _ = Parser::parse(src, "fuzz.scm");
});
