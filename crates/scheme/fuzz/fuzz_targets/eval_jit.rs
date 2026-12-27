#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use libfuzzer_sys::fuzz_target;
use macros_scheme::{Engine, JITTieringConfig, SandboxCapabilities, SandboxConfig, SchemeValue};

#[derive(Debug, Arbitrary)]
enum Expr {
    Param(u8),
    FixConst(i16),
    BigConst(u8),
    BinOp {
        op: u8,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    IfCmp {
        cmp: u8,
        a: Box<Expr>,
        b: Box<Expr>,
        t: Box<Expr>,
        f: Box<Expr>,
    },
    IfVal {
        cond: Box<Expr>,
        t: Box<Expr>,
        f: Box<Expr>,
    },
}

#[derive(Debug, Arbitrary)]
enum JitProgram {
    FixnumTree {
        arity: u8,
        body: Expr,
        args: Vec<Vec<i64>>,
    },
    TailLoop {
        step_a: i8,
        step_b: i8,
        mul_c: u8,
        iters: u8,
        a0: i16,
        b0: i16,
        c0: i8,
    },
    FloatTree {
        arity: u8,
        body: Expr,
        args: Vec<Vec<u8>>,
    },
    GuardedList {
        variant: u8,
        cmp: u8,
        thresh: i8,
        elems: Vec<u8>,
    },
    RedefGlobal {
        a: i8,
        b: i8,
        n: u8,
    },
}

fn values_match(a: &SchemeValue, b: &SchemeValue) -> bool {
    match (a, b) {
        (SchemeValue::Float(x), SchemeValue::Float(y)) => {
            (x.is_nan() && y.is_nan())
                || (x == y)
                || (x - y).abs() <= 1e-12 * x.abs().max(y.abs()).max(1.0)
        }
        (SchemeValue::List(xs), SchemeValue::List(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| values_match(x, y))
        }
        _ => a == b,
    }
}

fn render_fixnum_expr(expr: &Expr, params: &[&str], depth: usize) -> String {
    if depth == 0 {
        return match expr {
            Expr::Param(i) => params[(*i as usize) % params.len()].to_string(),
            Expr::FixConst(v) => v.to_string(),
            Expr::BigConst(i) => {
                const BIGS: &[i64] = &[
                    0,
                    1,
                    -1,
                    127,
                    -128,
                    (1i64 << 46),
                    -(1i64 << 46),
                    (1i64 << 47) - 1,
                    -(1i64 << 47),
                ];
                BIGS[(*i as usize) % BIGS.len()].to_string()
            }
            _ => params[0].to_string(),
        };
    }

    match expr {
        Expr::Param(_) | Expr::FixConst(_) | Expr::BigConst(_) => {
            render_fixnum_expr(expr, params, 0)
        }
        Expr::BinOp { op, lhs, rhs } => {
            let op_s = ["+", "-", "*"][(*op as usize) % 3];
            format!(
                "({op_s} {} {})",
                render_fixnum_expr(lhs, params, depth - 1),
                render_fixnum_expr(rhs, params, depth - 1)
            )
        }
        Expr::IfCmp { cmp, a, b, t, f } => {
            let cmp_s = ["<", "<=", ">", ">=", "="][(*cmp as usize) % 5];
            format!(
                "(if ({cmp_s} {} {}) {} {})",
                render_fixnum_expr(a, params, depth - 1),
                render_fixnum_expr(b, params, depth - 1),
                render_fixnum_expr(t, params, depth - 1),
                render_fixnum_expr(f, params, depth - 1),
            )
        }
        Expr::IfVal { cond, t, f } => {
            format!(
                "(if {} {} {})",
                render_fixnum_expr(cond, params, depth - 1),
                render_fixnum_expr(t, params, depth - 1),
                render_fixnum_expr(f, params, depth - 1),
            )
        }
    }
}

fn render_float_expr(expr: &Expr, params: &[&str], depth: usize) -> String {
    if depth == 0 {
        return match expr {
            Expr::Param(i) => params[(*i as usize) % params.len()].to_string(),
            Expr::FixConst(v) => format!("{:.2}", (*v as f64) * 0.25),
            Expr::BigConst(i) => {
                const SPECIALS: &[&str] = &[
                    "0.0", "-0.0", "1.0", "-1.0", "2.5", "+inf.0", "-inf.0", "+nan.0",
                ];
                SPECIALS[(*i as usize) % SPECIALS.len()].to_string()
            }
            _ => params[0].to_string(),
        };
    }

    match expr {
        Expr::Param(_) | Expr::FixConst(_) | Expr::BigConst(_) => {
            render_float_expr(expr, params, 0)
        }
        Expr::BinOp { op, lhs, rhs } => {
            let op_s = ["+", "-", "*", "/"][(*op as usize) % 4];
            format!(
                "({op_s} {} {})",
                render_float_expr(lhs, params, depth - 1),
                render_float_expr(rhs, params, depth - 1)
            )
        }
        Expr::IfCmp { cmp, a, b, t, f } => {
            let cmp_s = ["<", "<=", ">", ">=", "="][(*cmp as usize) % 5];
            format!(
                "(if ({cmp_s} {} {}) {} {})",
                render_float_expr(a, params, depth - 1),
                render_float_expr(b, params, depth - 1),
                render_float_expr(t, params, depth - 1),
                render_float_expr(f, params, depth - 1),
            )
        }
        Expr::IfVal { cond, t, f } => {
            format!(
                "(if {} {} {})",
                render_float_expr(cond, params, depth - 1),
                render_float_expr(t, params, depth - 1),
                render_float_expr(f, params, depth - 1),
            )
        }
    }
}

fn run_differential(prog: &JitProgram) {
    let sandbox = SandboxConfig::strict(50_000, 4 * 1024 * 1024, 128, SandboxCapabilities::NONE);
    let mut interp = Engine::with_config(sandbox.clone(), JITTieringConfig::DISABLED);
    let mut jit = Engine::with_config(
        sandbox,
        JITTieringConfig {
            enabled: true,
            compile_threshold: 1,
        },
    );

    let (def, calls): (String, Vec<String>) = match prog {
        JitProgram::FixnumTree { arity, body, args } => {
            let param_pool = ["a", "b", "c", "d"];
            let n = 1 + ((*arity as usize) % 4);
            let params = &param_pool[..n];
            let def = format!(
                "(define (f {}) {})",
                params.join(" "),
                render_fixnum_expr(body, params, 3)
            );
            let mut calls = Vec::new();
            for row in args.iter().take(6) {
                if row.len() < n {
                    continue;
                }
                let rendered: Vec<String> = row.iter().take(n).map(i64::to_string).collect();
                calls.push(format!("(f {})", rendered.join(" ")));
            }
            if calls.len() < 3 {
                let zeros = vec!["1"; n].join(" ");
                calls.push(format!("(f {zeros})"));
                calls.push(format!("(f {zeros})"));
                calls.push(format!("(f {zeros})"));
            }
            (def, calls)
        }
        JitProgram::TailLoop {
            step_a,
            step_b,
            mul_c,
            iters,
            a0,
            b0,
            c0,
        } => {
            let m = 1 + (*mul_c % 3);
            let n = (*iters % 40) as i64;
            let def = format!(
                "(define (f n a b c) (if (<= n 0) (+ a (- b c)) (f (- n 1) (+ a {step_a}) (+ b {step_b}) (+ (* c {m}) n))))"
            );
            let calls = vec![
                format!("(f 3 {a0} {b0} {c0})"),
                format!("(f 5 {a0} {b0} {c0})"),
                format!("(f {n} {a0} {b0} {c0})"),
            ];
            (def, calls)
        }
        JitProgram::FloatTree { arity, body, args } => {
            let param_pool = ["x", "y", "z", "w"];
            let n = 1 + ((*arity as usize) % 4);
            let params = &param_pool[..n];
            let def = format!(
                "(define (f {}) {})",
                params.join(" "),
                render_float_expr(body, params, 3)
            );
            const FLOAT_ARGS: &[&str] = &[
                "0.0", "-0.0", "1.5", "-3.25", "10.0", "+inf.0", "-inf.0", "+nan.0",
            ];
            let mut calls = Vec::new();
            for row in args.iter().take(6) {
                if row.len() < n {
                    continue;
                }
                let rendered: Vec<&str> = row
                    .iter()
                    .take(n)
                    .map(|b| FLOAT_ARGS[(*b as usize) % FLOAT_ARGS.len()])
                    .collect();
                calls.push(format!("(f {})", rendered.join(" ")));
            }
            if calls.len() < 3 {
                let ones = vec!["1.5"; n].join(" ");
                calls.push(format!("(f {ones})"));
                calls.push(format!("(f {ones})"));
                calls.push(format!("(f {ones})"));
            }
            (def, calls)
        }
        JitProgram::GuardedList {
            variant,
            cmp,
            thresh,
            elems,
        } => {
            let cmp_s = ["<", "<=", ">", ">=", "="][(*cmp as usize) % 5];
            let def = match variant % 3 {
                0 => format!(
                    "(define (f xs acc) (if (null? xs) acc (if ({cmp_s} (car xs) {thresh}) (f (cdr xs) (+ acc (car xs))) (f (cdr xs) (- acc 1)))))"
                ),
                1 => format!(
                    "(define (f xs acc) (if (not (pair? xs)) acc (f (cdr xs) (+ acc (if (eq? (car xs) {thresh}) 10 (car xs))))))"
                ),
                _ => "(define (f xs acc) (let ((done (null? xs))) (if done acc (f (cdr xs) (+ acc (car xs))))))"
                    .to_string(),
            };
            let mut list_items = Vec::new();
            for &b in elems.iter().take(24) {
                match b % 10 {
                    0 => list_items.push("3.5".to_string()),
                    1 => list_items.push(((1i64 << 47) - 5).to_string()),
                    _ => list_items.push(((b as i8) as i64).to_string()),
                }
            }
            let calls = vec![
                "(f '(1 2 3 4) 0)".to_string(),
                "(f '(5 6 7 8) 0)".to_string(),
                format!("(f '({}) 0)", list_items.join(" ")),
            ];
            (def, calls)
        }
        JitProgram::RedefGlobal { a, b, n } => {
            let steps = (*n % 15) as i64;
            let def = format!("(define (f k) (if (<= k 0) 0 (+ {a} (f (- k 1)))))");
            let calls = vec![
                format!("(f {steps})"),
                format!("(f {steps})"),
                format!("(set! f (lambda (k) (+ (* k {b}) {a})))"),
                format!("(f {steps})"),
                format!("(f {steps})"),
            ];
            (def, calls)
        }
    };

    if interp.eval(&def).is_err() || jit.eval(&def).is_err() {
        return;
    }

    for call in calls {
        match (interp.eval(&call), jit.eval(&call)) {
            (Ok(iv), Ok(jv)) => {
                assert!(
                    values_match(&iv, &jv),
                    "JIT/interpreter mismatch:\n  def: {def}\n  call: {call}\n  interp: {iv:?}\n  jit: {jv:?}"
                );
            }
            (Err(_), Err(_)) => {}
            (ir, jr) => {
                panic!(
                    "JIT/interpreter Ok/Err mismatch:\n  def: {def}\n  call: {call}\n  interp: {ir:?}\n  jit: {jr:?}"
                );
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 4096 {
        return;
    }

    if data[0] & 1 == 0 {
        // Mode A: Structured differential fuzzing (interpreter vs JIT).
        if let Ok(prog) = JitProgram::arbitrary(&mut Unstructured::new(&data[1..])) {
            run_differential(&prog);
        }
    } else {
        // Mode B: Arbitrary UTF-8 Scheme programs executed under JIT with compile_threshold=1.
        let Ok(src) = std::str::from_utf8(&data[1..]) else {
            return;
        };
        let sandbox = SandboxConfig::strict(5_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
        let mut engine = Engine::with_config(
            sandbox,
            JITTieringConfig {
                enabled: true,
                compile_threshold: 1,
            },
        );
        let _ = engine.eval_named(src, "fuzz_jit.scm");
        let ok = engine.eval("42");
        assert_eq!(ok.ok(), Some(SchemeValue::Int(42)));
    }
});
