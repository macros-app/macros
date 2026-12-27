use macros_scheme::jit::arm64_assembler::{ARM64Assembler, Condition, Reg};
use macros_scheme::jit::x86_64_assembler::{Gpr, X86Assembler, X86Cond, Xmm};
use macros_scheme::{Engine, JITTieringConfig, SandboxConfig, SchemeValue};

/// Deterministic SplitMix64 PRNG so every property test failure is 100% reproducible.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_usize(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn gen_i64(&mut self, lo: i64, hi: i64) -> i64 {
        let span = (hi - lo + 1) as u64;
        lo + (self.next_u64() % span) as i64
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.gen_usize(items.len())]
    }
}

fn new_interp_and_jit() -> (Engine, Engine) {
    let interp = Engine::with_config(SandboxConfig::default(), JITTieringConfig::DISABLED);
    let jit = Engine::with_config(
        SandboxConfig::default(),
        JITTieringConfig {
            enabled: true,
            compile_threshold: 2,
        },
    );
    (interp, jit)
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

fn gen_fixnum_expr(rng: &mut Rng, params: &[&str], depth: usize) -> String {
    if depth == 0 {
        return match rng.gen_usize(3) {
            0 => (*rng.pick(params)).to_string(),
            1 => rng.gen_i64(-25, 25).to_string(),
            _ => {
                // Mix small constants with occasional large constants to exercise mov_imm64 & overflow paths.
                let specials = [0i64, 1, -1, 127, -128, 100_000, -100_000, 1_000_000_000];
                rng.pick(&specials).to_string()
            }
        };
    }

    match rng.gen_usize(5) {
        0..=2 => {
            let op = *rng.pick(&["+", "-", "*"]);
            let lhs = gen_fixnum_expr(rng, params, depth - 1);
            let rhs = gen_fixnum_expr(rng, params, depth - 1);
            format!("({op} {lhs} {rhs})")
        }
        3 => {
            // Branch on integer comparison (exercises both fused cmp+jcc and branch patching).
            let cmp = *rng.pick(&["<", "<=", ">", ">=", "="]);
            let a = gen_fixnum_expr(rng, params, depth - 1);
            let b = gen_fixnum_expr(rng, params, depth - 1);
            let t = gen_fixnum_expr(rng, params, depth - 1);
            let f = gen_fixnum_expr(rng, params, depth - 1);
            format!("(if ({cmp} {a} {b}) {t} {f})")
        }
        _ => {
            // Non-fused boolean result passed through an outer `if` (exercises `setcc` / `cset`).
            let cmp = *rng.pick(&["<", "<=", ">", ">=", "="]);
            let a = gen_fixnum_expr(rng, params, 0);
            let b = gen_fixnum_expr(rng, params, 0);
            let t = gen_fixnum_expr(rng, params, depth - 1);
            let f = gen_fixnum_expr(rng, params, depth - 1);
            format!("(if (if ({cmp} {a} {b}) 1 0) {t} {f})")
        }
    }
}

#[test]
fn prop_jit_fixnum_random_expr_trees_and_overflow_match_interpreter() {
    let mut rng = Rng::new(0xA11C_E001_5EED_0001);
    let (mut interp, mut jit) = new_interp_and_jit();
    let param_pool = ["a", "b", "c", "d"];

    for case in 0..80 {
        let arity = 1 + rng.gen_usize(4);
        let params = &param_pool[..arity];
        let depth = 1 + rng.gen_usize(3);
        let body = gen_fixnum_expr(&mut rng, params, depth);
        let fname = format!("fix_prop_{case}");
        let def = format!("(define ({fname} {}) {body})", params.join(" "));

        interp.eval(&def).unwrap();
        jit.eval(&def).unwrap();

        // Warm up + test random normal inputs + overflow-triggering extreme inputs.
        let mut arg_sets: Vec<Vec<i64>> = Vec::with_capacity(8);
        for _ in 0..6 {
            arg_sets.push((0..arity).map(|_| rng.gen_i64(-1000, 1000)).collect());
        }
        // Extreme 48-bit / 64-bit boundary inputs to test overflow deopt -> BigInt.
        let extremes = [
            (1i64 << 46),
            -(1i64 << 46),
            (1i64 << 47) - 1,
            -(1i64 << 47),
            1_000_000_000_000i64,
        ];
        for _ in 0..2 {
            arg_sets.push((0..arity).map(|_| *rng.pick(&extremes)).collect());
        }

        for args in arg_sets {
            let call = format!(
                "({fname} {})",
                args.iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let iv = interp.eval(&call).unwrap();
            let jv = jit.eval(&call).unwrap();
            assert_eq!(
                iv, jv,
                "Fixnum JIT mismatch on case {case}:\n  def: {def}\n  call: {call}\n  interp: {iv}\n  jit: {jv}"
            );
        }
    }

    // Regression checks: Scheme truthiness (`0` is truthy) and boolean returns (`#t`/`#f`)
    // must match the interpreter even under hot JIT calls.
    interp
        .eval("(define (zero-truthy x) (if x 100 200)) (define (is-lt a b) (< a b))")
        .unwrap();
    jit.eval("(define (zero-truthy x) (if x 100 200)) (define (is-lt a b) (< a b))")
        .unwrap();
    for x in [0, 1, -1, 0, 0] {
        let call = format!("(zero-truthy {x})");
        assert_eq!(interp.eval(&call).unwrap(), jit.eval(&call).unwrap());
    }
    for (a, b) in [(1, 2), (2, 1), (3, 3), (-5, 0)] {
        let call = format!("(is-lt {a} {b})");
        assert_eq!(interp.eval(&call).unwrap(), jit.eval(&call).unwrap());
    }

    let stats = jit.jit_statistics();
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    {
        assert!(stats.jit_memory_available);
        assert!(stats.compiled_functions >= 20, "got {stats:?}");
        assert!(stats.native_invocations > 0, "got {stats:?}");
    }
    let _ = stats;
}

#[test]
fn prop_jit_fixnum_loops_and_non_tail_recursion_match_interpreter() {
    let mut rng = Rng::new(0xB00B_1E55_CAFE_0002);
    let (mut interp, mut jit) = new_interp_and_jit();

    // 1. Random tail-recursive loops (arity 2..=4) exercising OSR & multi-param back-edges.
    for case in 0..40 {
        let step_a = rng.gen_i64(1, 5);
        let step_b = rng.gen_i64(-7, 7);
        let mul_c = rng.gen_i64(1, 3);
        let use_4_args = rng.gen_usize(2) == 0;

        let def = if use_4_args {
            format!(
                r#"
                (define (loop4_{case} n a b c)
                  (if (<= n 0)
                      (+ a (- b c))
                      (loop4_{case} (- n 1) (+ a {step_a}) (+ b {step_b}) (+ (* c {mul_c}) n))))
                "#
            )
        } else {
            format!(
                r#"
                (define (loop3_{case} n acc cur)
                  (if (<= n 0)
                      acc
                      (loop3_{case} (- n 1) (+ acc cur) (+ cur {step_a}))))
                "#
            )
        };
        interp.eval(&def).unwrap();
        jit.eval(&def).unwrap();

        for trial in 0..5 {
            let n = if trial == 4 { 40 } else { rng.gen_i64(0, 18) };
            let call = if use_4_args {
                let a0 = rng.gen_i64(-10, 10);
                let b0 = rng.gen_i64(-10, 10);
                let c0 = rng.gen_i64(-3, 3);
                format!("(loop4_{case} {n} {a0} {b0} {c0})")
            } else {
                let a0 = rng.gen_i64(-20, 20);
                let c0 = rng.gen_i64(-5, 5);
                format!("(loop3_{case} {n} {a0} {c0})")
            };
            let iv = interp.eval(&call).unwrap();
            let jv = jit.eval(&call).unwrap();
            assert_eq!(
                iv, jv,
                "Tail-loop JIT mismatch on case {case}:\n  def: {def}\n  call: {call}"
            );
        }
    }

    // 2. Random non-tail recursive functions with 1, 2, and 3 live values below the recursive call
    //    (stresses caller-saved expression stack spill/reload and return-value register handling).
    for case in 0..30 {
        let k1 = rng.gen_i64(-5, 5);
        let k2 = rng.gen_i64(-5, 5);
        let pattern = rng.gen_usize(3);
        let def = match pattern {
            0 => format!(
                // 1 live value below call: (+ (rec (- n 1) a) (rec (- n 2) (+ a k1)))
                r#"
                (define (rec_{case} n a)
                  (if (<= n 1)
                      (+ n a)
                      (+ (rec_{case} (- n 1) a)
                         (rec_{case} (- n 2) (+ a {k1})))))
                "#
            ),
            1 => format!(
                // 2 live values below second call: (+ (+ a k1) (+ (rec (- n 1) ...) (rec (- n 2) ...)))
                r#"
                (define (rec_{case} n a)
                  (if (<= n 1)
                      (- a n)
                      (+ (+ a {k1})
                         (+ (rec_{case} (- n 1) (+ a {k2}))
                            (rec_{case} (- n 2) a)))))
                "#
            ),
            _ => format!(
                // 3-arg non-tail recursion with live values below call
                r#"
                (define (rec3_{case} n a b)
                  (if (<= n 0)
                      (+ a b)
                      (+ (+ a b)
                         (- (rec3_{case} (- n 1) (+ a {k1}) (+ b {k2}))
                            {k1}))))
                "#
            ),
        };
        interp.eval(&def).unwrap();
        jit.eval(&def).unwrap();

        for _ in 0..5 {
            let n = rng.gen_i64(0, 9);
            let a = rng.gen_i64(-20, 20);
            let call = if pattern == 2 {
                let b = rng.gen_i64(-20, 20);
                format!("(rec3_{case} {n} {a} {b})")
            } else {
                format!("(rec_{case} {n} {a})")
            };
            let iv = interp.eval(&call).unwrap();
            let jv = jit.eval(&call).unwrap();
            assert_eq!(
                iv, jv,
                "Non-tail recursive JIT mismatch on case {case}:\n  def: {def}\n  call: {call}"
            );
        }
    }
}

fn gen_float_expr(rng: &mut Rng, params: &[&str], depth: usize) -> String {
    if depth == 0 {
        return match rng.gen_usize(3) {
            0 => (*rng.pick(params)).to_string(),
            1 => format!("{:.2}", rng.gen_i64(-20, 20) as f64 * 0.5),
            _ => {
                let specials = ["0.0", "1.0", "-1.0", "2.5", "-0.25", "10.0"];
                (*rng.pick(&specials)).to_string()
            }
        };
    }

    match rng.gen_usize(4) {
        0..=2 => {
            let op = *rng.pick(&["+", "-", "*", "/"]);
            let lhs = gen_float_expr(rng, params, depth - 1);
            let rhs = gen_float_expr(rng, params, depth - 1);
            format!("({op} {lhs} {rhs})")
        }
        _ => {
            let cmp = *rng.pick(&["<", "<=", ">", ">=", "="]);
            let a = gen_float_expr(rng, params, depth - 1);
            let b = gen_float_expr(rng, params, depth - 1);
            let t = gen_float_expr(rng, params, depth - 1);
            let f = gen_float_expr(rng, params, depth - 1);
            format!("(if ({cmp} {a} {b}) {t} {f})")
        }
    }
}

#[test]
fn prop_jit_float64_expressions_recursion_and_ieee_specials_match_interpreter() {
    let mut rng = Rng::new(0xF10A_7640_1337_0003);
    let (mut interp, mut jit) = new_interp_and_jit();
    let param_pool = ["x", "y", "z", "w"];

    // 1. Random float64 expression trees tested on normal, zero, inf, and NaN arguments.
    for case in 0..60 {
        let arity = 1 + rng.gen_usize(4);
        let params = &param_pool[..arity];
        let body = gen_float_expr(&mut rng, params, 2);
        let fname = format!("flt_prop_{case}");
        let def = format!("(define ({fname} {}) {body})", params.join(" "));

        interp.eval(&def).unwrap();
        jit.eval(&def).unwrap();

        let special_args = [
            "0.0", "-0.0", "1.5", "-3.25", "100.5", "+inf.0", "-inf.0", "+nan.0",
        ];
        for trial in 0..8 {
            let args: Vec<String> = (0..arity)
                .map(|_| {
                    if trial < 4 {
                        format!("{:.3}", rng.gen_i64(-50, 50) as f64 * 0.25)
                    } else {
                        (*rng.pick(&special_args)).to_string()
                    }
                })
                .collect();
            let call = format!("({fname} {})", args.join(" "));
            match (interp.eval(&call), jit.eval(&call)) {
                (Ok(iv), Ok(jv)) => assert!(
                    values_match(&iv, &jv),
                    "Float64 JIT mismatch on case {case}:\n  def: {def}\n  call: {call}\n  interp: {iv}\n  jit: {jv}"
                ),
                (Err(_), Err(_)) => {} // Both raised division-by-zero cleanly.
                (ir, jr) => panic!(
                    "Float64 JIT Ok/Err mismatch on case {case}:\n  def: {def}\n  call: {call}\n  interp: {ir:?}\n  jit: {jr:?}"
                ),
            }
        }
    }

    // 2. Random float64 iterative loops & non-tail recursive functions.
    for case in 0..20 {
        let delta = (rng.gen_i64(1, 9) as f64) * 0.25;
        let def = format!(
            r#"
            (define (frec_{case} n a)
              (if (< n 1.5)
                  (+ a {delta})
                  (+ (frec_{case} (- n 1.0) (+ a 0.5))
                     (frec_{case} (- n 2.0) (- a 0.25)))))
            "#
        );
        interp.eval(&def).unwrap();
        jit.eval(&def).unwrap();

        for _ in 0..5 {
            let n = rng.gen_i64(0, 8) as f64;
            let a = (rng.gen_i64(-10, 10) as f64) * 0.5;
            let call = format!("(frec_{case} {n:.1} {a:.1})");
            let iv = interp.eval(&call).unwrap();
            let jv = jit.eval(&call).unwrap();
            assert!(
                values_match(&iv, &jv),
                "Float64 recursive JIT mismatch on case {case}:\n  def: {def}\n  call: {call}\n  interp: {iv}\n  jit: {jv}"
            );
        }
    }
}

#[test]
fn prop_jit_guarded_value_lists_predicates_and_deopt_match_interpreter() {
    let mut rng = Rng::new(0x60A2_DED0_5EED_0004);
    let (mut interp, mut jit) = new_interp_and_jit();

    // Generate varied Tier 3 guarded-value list processors (sum, filtered sum, length, pair/not/eq checks).
    for case in 0..30 {
        let thresh = rng.gen_i64(-15, 15);
        let cmp = *rng.pick(&["<", "<=", ">", ">=", "="]);
        let variant = rng.gen_usize(3);
        let def = match variant {
            0 => format!(
                r#"
                (define (g_{case} xs acc)
                  (if (null? xs)
                      acc
                      (if ({cmp} (car xs) {thresh})
                          (g_{case} (cdr xs) (+ acc (car xs)))
                          (g_{case} (cdr xs) (- acc 1)))))
                "#
            ),
            1 => format!(
                r#"
                (define (g_{case} xs acc)
                  (if (not (pair? xs))
                      acc
                      (g_{case} (cdr xs) (+ acc (if (eq? (car xs) {thresh}) 10 (car xs))))))
                "#
            ),
            _ => format!(
                // Non-fused predicate results (`is_null`, `is_pair`, `not`, `eq?`)
                r#"
                (define (g_{case} xs acc)
                  (let ((done (null? xs)))
                    (if done
                        acc
                        (g_{case} (cdr xs) (+ acc (car xs))))))
                "#
            ),
        };
        interp.eval(&def).unwrap();
        jit.eval(&def).unwrap();

        // Run on random fixnum lists (triggers Tier 3 compilation & native execution).
        for _ in 0..6 {
            let len = rng.gen_usize(25);
            let elems: Vec<String> = (0..len).map(|_| rng.gen_i64(-30, 30).to_string()).collect();
            let call = format!("(g_{case} '({}) 0)", elems.join(" "));
            let iv = interp.eval(&call).unwrap();
            let jv = jit.eval(&call).unwrap();
            assert_eq!(
                iv, jv,
                "Guarded JIT mismatch (fixnum list) on case {case}:\n  def: {def}\n  call: {call}"
            );
        }

        // Run on a list containing near-48-bit fixnums to force 48-bit re-box overflow deopt!
        let big_fix = (1i64 << 47) - 5;
        let overflow_call = format!("(g_{case} '({big_fix} 100 200) 0)");
        let iv = interp.eval(&overflow_call).unwrap();
        let jv = jit.eval(&overflow_call).unwrap();
        assert_eq!(
            iv, jv,
            "Guarded JIT mismatch (48-bit overflow deopt) on case {case}:\n  call: {overflow_call}"
        );

        // Run on a mixed fixnum+float list to force mid-loop inline fixnum guard deopt!
        let mixed_call = format!("(g_{case} '(1 2 3.5 4) 0)");
        let iv = interp.eval(&mixed_call).unwrap();
        let jv = jit.eval(&mixed_call).unwrap();
        assert!(
            values_match(&iv, &jv),
            "Guarded JIT mismatch (mixed float deopt) on case {case}:\n  call: {mixed_call}\n  interp: {iv}\n  jit: {jv}"
        );

        // Variant 1 also accepts improper/non-pair tails cleanly via `(not (pair? xs))`.
        if variant == 1 {
            let non_pair_call = format!("(g_{case} 42 7)");
            assert_eq!(
                interp.eval(&non_pair_call).unwrap(),
                jit.eval(&non_pair_call).unwrap()
            );
        }
    }
}

#[test]
fn prop_jit_speculative_global_redefinition_invalidation() {
    let mut rng = Rng::new(0x14A1_1DA7_E000_0005);
    let (mut interp, mut jit) = new_interp_and_jit();

    for case in 0..25 {
        let a = rng.gen_i64(1, 6);
        let b = rng.gen_i64(2, 9);
        let fname = format!("redef_{case}");

        let def1 = format!("(define ({fname} n) (if (<= n 0) 0 (+ {a} ({fname} (- n 1)))))");
        interp.eval(&def1).unwrap();
        jit.eval(&def1).unwrap();

        // Warm up until JIT-compiled and natively invoked.
        for n in [10, 12, 14, 15] {
            let call = format!("({fname} {n})");
            assert_eq!(interp.eval(&call).unwrap(), jit.eval(&call).unwrap());
        }

        // Redefine via `set!` to a completely different body and verify invalidation.
        let redef = format!("(set! {fname} (lambda (n) (+ (* n {b}) {a})))");
        interp.eval(&redef).unwrap();
        jit.eval(&redef).unwrap();

        for _ in 0..4 {
            let n = rng.gen_i64(-20, 20);
            let call = format!("({fname} {n})");
            assert_eq!(
                interp.eval(&call).unwrap(),
                jit.eval(&call).unwrap(),
                "Stale JIT code after global redefinition on case {case}"
            );
        }
    }
}

#[test]
fn prop_x86_64_and_arm64_assembler_encoding_invariants() {
    let mut rng = Rng::new(0xE4C0_DE00_1234_0006);

    let all_gprs = [
        Gpr::Rax,
        Gpr::Rcx,
        Gpr::Rdx,
        Gpr::Rbx,
        Gpr::Rsp,
        Gpr::Rbp,
        Gpr::Rsi,
        Gpr::Rdi,
        Gpr::R8,
        Gpr::R9,
        Gpr::R10,
        Gpr::R11,
        Gpr::R12,
        Gpr::R13,
        Gpr::R14,
        Gpr::R15,
    ];
    let all_xmms = [
        Xmm::Xmm0,
        Xmm::Xmm1,
        Xmm::Xmm2,
        Xmm::Xmm3,
        Xmm::Xmm6,
        Xmm::Xmm7,
        Xmm::Xmm8,
        Xmm::Xmm10,
        Xmm::Xmm15,
    ];
    let all_conds = [
        X86Cond::Eq,
        X86Cond::Ne,
        X86Cond::Lt,
        X86Cond::Le,
        X86Cond::Gt,
        X86Cond::Ge,
        X86Cond::Below,
        X86Cond::BelowEq,
        X86Cond::Above,
        X86Cond::AboveEq,
        X86Cond::Overflow,
        X86Cond::Parity,
    ];

    // 1. Randomized x86-64 branch patching (forward & backward) verifies exact rel32 arithmetic.
    for _ in 0..100 {
        let mut asm = X86Assembler::new();
        let back_target = asm.current_offset();
        let pad_before = 1 + rng.gen_usize(12);
        for _ in 0..pad_before {
            let dst = *rng.pick(&all_gprs);
            let src = *rng.pick(&all_gprs);
            asm.add_rr(dst, src);
        }

        let fwd_patch = if rng.gen_usize(2) == 0 {
            asm.jmp_rel32()
        } else {
            asm.jcc_rel32(*rng.pick(&all_conds))
        };

        let pad_mid = 1 + rng.gen_usize(12);
        for _ in 0..pad_mid {
            let x1 = *rng.pick(&all_xmms);
            let x2 = *rng.pick(&all_xmms);
            asm.addsd(x1, x2);
        }

        let back_patch = asm.call_rel32();
        let fwd_target = asm.current_offset();
        asm.ret();

        asm.patch_rel32(fwd_patch, fwd_target);
        asm.patch_rel32(back_patch, back_target);

        let fwd_rel = i32::from_le_bytes(asm.bytes[fwd_patch..fwd_patch + 4].try_into().unwrap());
        assert_eq!(
            fwd_patch as isize + 4 + fwd_rel as isize,
            fwd_target as isize
        );

        let back_rel =
            i32::from_le_bytes(asm.bytes[back_patch..back_patch + 4].try_into().unwrap());
        assert_eq!(
            back_patch as isize + 4 + back_rel as isize,
            back_target as isize
        );
    }

    // 2. Randomized x86-64 memory addressing (all 16 base GPRs including RSP/R12 SIB and RBP/R13 disp0).
    let disps = [0i32, 8, -8, 127, -128, 128, -129, 4096, -4096];
    for &base in &all_gprs {
        for &disp in &disps {
            let mut asm = X86Assembler::new();
            let dst = *rng.pick(&all_gprs);
            let before = asm.current_offset();
            asm.mov_rm(dst, base, disp);
            let encoded = &asm.bytes[before..];
            // REX.W + 0x8B + ModR/M (+ optional SIB + disp)
            assert_eq!(encoded[0] & 0xF8, 0x48, "expected REX.W prefix");
            assert_eq!(encoded[1], 0x8B, "expected MOV r64, r/m64 opcode");
            let modrm = encoded[2];
            let base_low = base.low3();
            assert_eq!(modrm & 0x07, base_low);
            if base_low == 4 {
                // RSP/R12 MUST emit SIB byte 0x24 immediately after ModR/M.
                assert_eq!(encoded[3], 0x24, "missing SIB for RSP/R12");
            }
            if disp == 0 && base_low == 5 {
                // RBP/R13 with disp=0 MUST use mod=01 + disp8=0 (not RIP-relative mod=00).
                assert_eq!(modrm >> 6, 1, "RBP/R13 disp=0 must use mod=01");
                assert_eq!(encoded[3], 0);
            }
        }
    }

    // 3. Randomized ARM64 forward & backward branch patching invariants.
    for _ in 0..80 {
        let mut asm = ARM64Assembler::new();
        let back_word = asm.current_word_index();
        for _ in 0..(1 + rng.gen_usize(10)) {
            asm.add(Reg::X9, Reg::X9, Reg::X10);
        }
        let fwd_b = asm.b(0);
        let fwd_cond = asm.b_cond(Condition::Lt, 0);
        let fwd_cbz = asm.cbz(Reg::X9, 0);
        for _ in 0..(1 + rng.gen_usize(10)) {
            asm.sub(Reg::X9, Reg::X9, Reg::X10);
        }
        let back_bl = asm.bl(0);
        let fwd_word = asm.current_word_index();
        asm.ret();

        asm.patch_branch(fwd_b, fwd_word);
        asm.patch_branch(fwd_cond, fwd_word);
        asm.patch_branch(fwd_cbz, fwd_word);
        asm.patch_branch(back_bl, back_word);

        // Verify top opcodes preserved and signed imm26/imm19 decode back to exact target word.
        let b_word = asm.words[fwd_b];
        assert_eq!(b_word >> 26, 0x05);
        let b_off = ((b_word & 0x03FF_FFFF) as i32) << 6 >> 6;
        assert_eq!(fwd_b as isize + b_off as isize, fwd_word as isize);

        let cond_word = asm.words[fwd_cond];
        assert_eq!(cond_word >> 24, 0x54);
        let cond_off = (((cond_word >> 5) & 0x0007_FFFF) as i32) << 13 >> 13;
        assert_eq!(fwd_cond as isize + cond_off as isize, fwd_word as isize);

        let cbz_word = asm.words[fwd_cbz];
        assert_eq!(cbz_word >> 24, 0xB4);
        let cbz_off = (((cbz_word >> 5) & 0x0007_FFFF) as i32) << 13 >> 13;
        assert_eq!(fwd_cbz as isize + cbz_off as isize, fwd_word as isize);

        let bl_word = asm.words[back_bl];
        assert_eq!(bl_word >> 26, 0x25);
        let bl_off = ((bl_word & 0x03FF_FFFF) as i32) << 6 >> 6;
        assert_eq!(back_bl as isize + bl_off as isize, back_word as isize);
    }
}

#[test]
fn jit_recursive_stack_overflow_is_catchable_and_tree_recursion_restores_depth() {
    let mut engine = Engine::with_config(
        SandboxConfig::default(),
        JITTieringConfig {
            enabled: true,
            compile_threshold: 2,
        },
    );

    // Fixnum infinite non-tail recursion must raise catchable StackOverflow
    // rather than overflowing the native OS thread stack.
    let res = engine
        .eval(
            r#"
            (with-handler (lambda (e) "fixnum-overflow-caught")
              (let f ((n 0)) (+ 1 (f (+ n 1)))))
            "#,
        )
        .unwrap();
    assert_eq!(res, SchemeValue::String("fixnum-overflow-caught".into()));

    // Float64 infinite non-tail recursion must also raise catchable StackOverflow.
    let res = engine
        .eval(
            r#"
            (with-handler (lambda (e) "float-overflow-caught")
              (let f ((x 0.0)) (+ 1.0 (f (+ x 1.0)))))
            "#,
        )
        .unwrap();
    assert_eq!(res, SchemeValue::String("float-overflow-caught".into()));

    // Binary tree recursion (many total calls, shallow max depth) must still
    // run cleanly in the JIT without tripping the depth guard.
    engine
        .eval(
            r#"
            (define (fib-fix n)
              (if (<= n 1) n (+ (fib-fix (- n 1)) (fib-fix (- n 2)))))
            (define (fib-flt x)
              (if (<= x 1.0) x (+ (fib-flt (- x 1.0)) (fib-flt (- x 2.0)))))
            "#,
        )
        .unwrap();
    assert_eq!(engine.eval("(fib-fix 18)").unwrap(), SchemeValue::Int(2584));
    assert_eq!(
        engine.eval("(fib-flt 16.0)").unwrap(),
        SchemeValue::Float(987.0)
    );

    // Deep finite non-tail recursion deeper than MAX_NATIVE_JIT_DEPTH (2048)
    // but within sandbox.max_call_depth (4096) must fall back to the heap VM
    // call stack and return the exact result without overflowing the native stack.
    engine
        .eval(
            r#"
            (define (sum-down n)
              (if (<= n 0) 0 (+ 1 (sum-down (- n 1)))))
            "#,
        )
        .unwrap();
    assert_eq!(
        engine.eval("(sum-down 2500)").unwrap(),
        SchemeValue::Int(2500)
    );
}
