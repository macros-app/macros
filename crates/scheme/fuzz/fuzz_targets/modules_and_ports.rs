#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use macros_scheme::{Engine, JITTieringConfig, SandboxCapabilities, SandboxConfig, SchemeValue};

#[derive(Arbitrary, Debug)]
enum ImportSpec {
    Whole(u8),
    OnlyIn(u8, u8),
    PrefixIn(u8, u8),
}

#[derive(Arbitrary, Debug)]
struct VirtualModSpec {
    import_other: Option<ImportSpec>,
    val: i8,
    export_macro: bool,
    raw_extra: String,
}

#[derive(Arbitrary, Debug)]
enum PortOp {
    ReadTextPort { input: String, mode: u8 },
    WriteTextPort { payload: String, use_write: bool },
    BinaryPort { bytes: Vec<u8>, chunk: u8 },
    CyclicPrint { kind: u8 },
    DefineLibrary { lib_id: u8, val: i8 },
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    modules: Vec<VirtualModSpec>,
    top_imports: Vec<ImportSpec>,
    port_ops: Vec<PortOp>,
    raw_program: String,
}

fn mod_name(idx: u8) -> &'static str {
    const NAMES: [&str; 4] = ["m0", "m1", "m2", "m3"];
    NAMES[(idx as usize) % NAMES.len()]
}

fn sym_name(idx: u8) -> &'static str {
    const SYMS: [&str; 4] = ["f", "v", "inc", "m"];
    SYMS[(idx as usize) % SYMS.len()]
}

fn render_import(spec: &ImportSpec) -> String {
    match spec {
        ImportSpec::Whole(m) => format!("(require \"{}\")", mod_name(*m)),
        ImportSpec::OnlyIn(m, s) => {
            format!("(require (only-in \"{}\" {}))", mod_name(*m), sym_name(*s))
        }
        ImportSpec::PrefixIn(m, p) => {
            let pfx = ["p0:", "p1:", "x-", "ns/"][(*p as usize) % 4];
            format!("(require (prefix-in \"{}\" {}))", mod_name(*m), pfx)
        }
    }
}

fn escape_scheme_str(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars) + 2);
    out.push('"');
    for ch in s.chars().take(max_chars) {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\x0;"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fuzz_target!(|input: FuzzInput| {
    let mut sandbox = SandboxConfig::strict(20_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
    sandbox.modules.allow_virtual = true;
    sandbox.modules.allow_filesystem = false;

    let mut engine = Engine::with_config(sandbox, JITTieringConfig::DISABLED);

    // 1. Register virtual modules (may contain cycles, re-exports, syntax, or raw code).
    for (idx, m) in input.modules.iter().take(4).enumerate() {
        let name = mod_name(idx as u8);
        let mut src = String::new();
        if let Some(imp) = &m.import_other {
            src.push_str(&render_import(imp));
            src.push('\n');
        }
        src.push_str(&format!(
            "(provide f v inc)\n\
             (define v {})\n\
             (define (f x) (+ x v))\n\
             (define (inc x) (+ x 1))\n",
            m.val
        ));
        if m.export_macro {
            src.push_str("(define-syntax m (syntax-rules () ((m a) (+ a 1))))\n(provide m)\n");
        }
        if !m.raw_extra.is_empty() {
            let tail: String = m.raw_extra.chars().take(128).collect();
            src.push_str(&tail);
            src.push('\n');
        }
        engine.register_module(name, src);
    }

    // 2. Drive top-level imports, define-library, and textual/binary port ops.
    let mut program = String::from("(begin\n");
    for imp in input.top_imports.iter().take(4) {
        program.push_str(&render_import(imp));
        program.push('\n');
    }

    for op in input.port_ops.iter().take(8) {
        match op {
            PortOp::ReadTextPort { input: text, mode } => {
                let lit = escape_scheme_str(text, 256);
                let action = match mode % 5 {
                    0 => {
                        "(let loop ((acc '())) (let ((d (read p))) (if (eof-object? d) acc (loop (cons d acc)))))"
                    }
                    1 => "(list (peek-char p) (read-char p) (read-line p))",
                    2 => "(read-string 32 p)",
                    3 => "(begin (close-input-port p) (input-port-open? p))",
                    _ => "(list (input-port? p) (textual-port? p) (read p))",
                };
                program.push_str(&format!("(let ((p (open-input-string {lit}))) {action})\n"));
            }
            PortOp::WriteTextPort { payload, use_write } => {
                let lit = escape_scheme_str(payload, 256);
                let op_name = if *use_write { "write" } else { "display" };
                program.push_str(&format!(
                    "(let ((p (open-output-string))) \
                       ({op_name} {lit} p) \
                       (write-char #\\! p) \
                       (write-string {lit} p) \
                       (let ((s (get-output-string p))) \
                         (close-output-port p) \
                         (string-length s)))\n"
                ));
            }
            PortOp::BinaryPort { bytes, chunk } => {
                let sample = &bytes[..bytes.len().min(64)];
                let mut bv = String::from("#u8(");
                for &b in sample {
                    bv.push_str(&b.to_string());
                    bv.push(' ');
                }
                bv.push(')');
                let k = 1 + (*chunk % 32);
                program.push_str(&format!(
                    "(let ((in (open-input-bytevector {bv})) (out (open-output-bytevector))) \
                       (let ((b0 (peek-u8 in)) (b1 (read-u8 in)) (rest (read-bytevector {k} in))) \
                         (when (integer? b1) (write-u8 b1 out)) \
                         (when (bytevector? rest) (write-bytevector rest out)) \
                         (let ((res (get-output-bytevector out))) \
                           (close-port in) (close-port out) (bytevector-length res))))\n"
                ));
            }
            PortOp::CyclicPrint { kind } => {
                let stmt = match kind % 3 {
                    0 => {
                        "(let ((c (cons 1 '()))) (set-cdr! c c) (let ((p (open-output-string))) (write c p) (get-output-string p)))"
                    }
                    1 => {
                        "(let ((v (vector 1 2))) (vector-set! v 0 v) (let ((p (open-output-string))) (display v p) (get-output-string p)))"
                    }
                    _ => {
                        "(let ((h (make-hash))) (hash-set! h 'self h) (let ((p (open-output-string))) (write h p) (get-output-string p)))"
                    }
                };
                program.push_str(stmt);
                program.push('\n');
            }
            PortOp::DefineLibrary { lib_id, val } => {
                let n = *lib_id % 4;
                program.push_str(&format!(
                    "(define-library (fuzz lib{n}) \
                       (export val{n} dbl{n}) \
                       (begin (define val{n} {val}) (define (dbl{n} x) (+ x val{n}))))\n\
                     (require (fuzz lib{n}))\n"
                ));
            }
        }
    }

    if !input.raw_program.is_empty() {
        let tail: String = input.raw_program.chars().take(256).collect();
        program.push_str(&tail);
        program.push('\n');
    }
    program.push(')');

    let _ = engine.eval_named(&program, "fuzz_modules_ports.scm");
    assert_eq!(engine.eval("42").ok(), Some(SchemeValue::Int(42)));
});
