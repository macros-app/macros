#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use libfuzzer_sys::fuzz_target;
use macros_scheme::{Engine, JITTieringConfig, SandboxCapabilities, SandboxConfig};

#[derive(Debug, Arbitrary)]
struct MacroFuzzInput {
    mode: u8,
    literals: Vec<u8>,
    clauses: Vec<MacroClause>,
    calls: Vec<MacroCall>,
    raw_tail: String,
}

#[derive(Debug, Arbitrary)]
struct MacroClause {
    pattern_kind: u8,
    template_kind: u8,
}

#[derive(Debug, Arbitrary)]
struct MacroCall {
    args: Vec<u8>,
}

fn sym_from_byte(b: u8) -> &'static str {
    const SYMS: &[&str] = &[
        "a", "b", "c", "x", "y", "z", "k", "v", "=>", "else", "_", "...", "m",
    ];
    SYMS[(b as usize) % SYMS.len()]
}

fn build_structured_macro_program(input: &MacroFuzzInput) -> String {
    let mut out = String::new();
    let lit_count = input.literals.len().min(3);
    let mut lits = Vec::with_capacity(lit_count);
    for &b in input.literals.iter().take(lit_count) {
        let s = sym_from_byte(b);
        if s != "..." && s != "_" {
            lits.push(s);
        }
    }

    out.push_str("(define-syntax m (syntax-rules (");
    out.push_str(&lits.join(" "));
    out.push_str(")\n");

    let clause_count = input.clauses.len().clamp(1, 5);
    for clause in input.clauses.iter().take(clause_count) {
        let pat = match clause.pattern_kind % 8 {
            0 => "(m x)",
            1 => "(m x y)",
            2 => "(m x ...)",
            3 => "(m (a b) ...)",
            4 => "(m a b . rest)",
            5 => "(m (k v ...) ...)",
            6 => "(m _ x ...)",
            _ => "(m x => y)",
        };
        let tmpl = match clause.template_kind % 8 {
            0 => "(list x)",
            1 => "(+ x y)",
            2 => "(list x ...)",
            3 => "(list (list a b) ...)",
            4 => "(cons a (list b rest))",
            5 => "(list (list k v ...) ...)",
            6 => "(let ((t x)) (list t x ...))",
            _ => "(if x y #f)",
        };
        out.push_str("  (");
        out.push_str(pat);
        out.push(' ');
        out.push_str(tmpl);
        out.push_str(")\n");
    }
    out.push_str("))\n");

    for call in input.calls.iter().take(4) {
        out.push_str("(m");
        for &arg in call.args.iter().take(6) {
            out.push(' ');
            match arg % 6 {
                0 => out.push_str("1"),
                1 => out.push_str("2"),
                2 => out.push_str("(1 2)"),
                3 => out.push_str("=>"),
                4 => out.push_str("(a 1 2)"),
                _ => out.push_str("#t"),
            }
        }
        out.push_str(")\n");
    }

    if !input.raw_tail.is_empty() && input.raw_tail.len() <= 256 {
        out.push_str(&input.raw_tail);
    }

    out
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 4096 {
        return;
    }

    let sandbox = SandboxConfig::strict(5_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
    let mut engine = Engine::with_config(sandbox, JITTieringConfig::DISABLED);

    // First bit chooses between raw UTF-8 macroexpand/compile and structured syntax-rules fuzzing.
    if data.first().is_some_and(|b| b & 1 == 0) {
        let Ok(src) = std::str::from_utf8(&data[1..]) else {
            return;
        };
        let _ = engine.macroexpand(src);
        let _ = engine.check_compile(src, "fuzz_macro.scm");
    } else if let Ok(structured) = MacroFuzzInput::arbitrary(&mut Unstructured::new(data)) {
        let src = build_structured_macro_program(&structured);
        let _ = engine.macroexpand(&src);
        let _ = engine.check_compile(&src, "fuzz_macro_struct.scm");
        if structured.mode & 2 != 0 {
            let _ = engine.eval_named(&src, "fuzz_macro_eval.scm");
        }
    }
});
