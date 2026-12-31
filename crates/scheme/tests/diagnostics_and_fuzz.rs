use macros_scheme::frontend::lexer::Lexer;
use macros_scheme::frontend::parser::Parser;
use macros_scheme::{
    Engine, FilesystemPolicy, JITTieringConfig, NetworkPolicy, SandboxCapabilities, SandboxConfig,
    SchemeError, SchemeValue,
};

/// Deterministic SplitMix64 PRNG so fuzz and property tests are 100% reproducible.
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

    fn next_usize(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn next_i64_range(&mut self, lo: i64, hi: i64) -> i64 {
        let span = (hi - lo + 1) as u64;
        lo + (self.next_u64() % span) as i64
    }
}

#[test]
fn rich_diagnostics_across_all_pipeline_stages() {
    let mut engine = Engine::new();

    // 1. Lexer error (unterminated string)
    let err = engine
        .eval_named("(define s \"unterminated\n", "lex_test.scm")
        .expect_err("unterminated string must fail");
    let formatted = engine.format_error(&err);
    assert!(formatted.contains("lex_test.scm"), "got:\n{formatted}");
    assert!(
        formatted.contains('^'),
        "expected caret marker:\n{formatted}"
    );

    // 2. Parser error (unclosed paren)
    let err = engine
        .eval_named("(define (f x)\n  (+ x 1)", "parse_test.scm")
        .expect_err("missing closing paren must fail");
    let formatted = engine.format_error(&err);
    assert!(formatted.contains("parse_test.scm"), "got:\n{formatted}");
    assert!(
        formatted.contains('^'),
        "expected caret marker:\n{formatted}"
    );

    // 3. Macro expansion error
    let err = engine
        .eval_named(
            "(define-syntax bad (syntax-rules () ((bad x y) (+ x y))))\n(bad 1)",
            "macro_test.scm",
        )
        .expect_err("macro pattern mismatch must fail");
    let formatted = engine.format_error(&err);
    assert!(formatted.contains("macro_test.scm"), "got:\n{formatted}");

    // 4. Compile error (malformed lambda)
    let err = engine
        .eval_named("(lambda (123) 42)", "compile_test.scm")
        .expect_err("numeric parameter must fail");
    let formatted = engine.format_error(&err);
    assert!(formatted.contains("compile_test.scm"), "got:\n{formatted}");

    // 5. Runtime unbound variable
    let err = engine
        .eval_named("(+ 1 nonexistent-symbol)", "unbound_test.scm")
        .expect_err("unbound variable must fail");
    assert!(matches!(err, SchemeError::UnboundVariable { .. }));
    let formatted = engine.format_error(&err);
    assert!(
        formatted.contains("nonexistent-symbol"),
        "got:\n{formatted}"
    );
    assert!(formatted.contains("unbound_test.scm"), "got:\n{formatted}");

    // 6. Runtime type error + multi-frame non-tail stack trace
    engine
        .eval_named(
            r#"
            (define (leaf x) (+ x "oops"))
            (define (middle x) (+ 1 (leaf x)))
            (define (top x) (+ 1 (middle x)))
            "#,
            "trace_test.scm",
        )
        .unwrap();
    let err = engine
        .eval_named("(top 5)", "trace_caller.scm")
        .expect_err("adding string to int must fail");
    let formatted = engine.format_error(&err);
    assert!(
        formatted.contains("leaf"),
        "missing leaf frame:\n{formatted}"
    );
    assert!(
        formatted.contains("middle"),
        "missing middle frame:\n{formatted}"
    );
    assert!(formatted.contains("top"), "missing top frame:\n{formatted}");

    // 7. Arity error
    let err = engine
        .eval_named("(top 1 2 3)", "arity_test.scm")
        .expect_err("wrong arity must fail");
    assert!(matches!(err, SchemeError::ArityError { .. }));
}

#[test]
fn deterministic_lexer_and_parser_fuzz_never_panics() {
    let mut rng = Rng::new(0x5EED_CAFE_1234_5678);
    let alphabet: &[&str] = &[
        "(", ")", "[", "]", "'", "`", ",", ",@", ".", "\"", "\\", ";", "\n", " ", "\t", "#t", "#f",
        "#\\", "#\\space", "#\\x3BB", "#(", "#u8(", "#|", "|#", "#;", "0", "1", "-42", "3.14",
        "1/2", "1e999", "+inf.0", "+nan.0", "x", "λ", "define", "lambda", "if", "|a b|", "😀",
        "\u{0000}", "\u{FFFD}",
    ];

    // 1. Random token soup
    for case in 0..800 {
        let len = 1 + rng.next_usize(40);
        let mut src = String::with_capacity(len * 3);
        for _ in 0..len {
            src.push_str(alphabet[rng.next_usize(alphabet.len())]);
        }
        let name = format!("fuzz_tok_{case}.scm");
        let _ = Lexer::new(&src, &name).tokenize();
        let _ = Parser::parse(&src, &name);
    }

    // 2. Random UTF-8 byte/char mutations of valid Scheme seeds
    let seeds = [
        "(define (f x) (+ x 1))",
        "`(a ,b ,@c #(1 2) #u8(0 255))",
        "#| outer #| inner |# outer |# (list #\\λ \"hi\\x41;\")",
        "(letrec ((even? (lambda (n) (if (= n 0) #t (odd? (- n 1))))) (odd? (lambda (n) (if (= n 0) #f (even? (- n 1)))))) (even? 6))",
    ];
    for case in 0..400 {
        let base = seeds[rng.next_usize(seeds.len())];
        let mut chars: Vec<char> = base.chars().collect();
        let mutations = 1 + rng.next_usize(6);
        for _ in 0..mutations {
            if chars.is_empty() {
                break;
            }
            let idx = rng.next_usize(chars.len());
            match rng.next_usize(3) {
                0 => {
                    chars.remove(idx);
                }
                1 => {
                    let ch = char::from_u32(rng.next_usize(0x120) as u32).unwrap_or(' ');
                    chars.insert(idx, ch);
                }
                _ => {
                    let ch = char::from_u32(rng.next_usize(0x120) as u32).unwrap_or('?');
                    chars[idx] = ch;
                }
            }
        }
        let mutated: String = chars.into_iter().collect();
        let _ = Parser::parse(&mutated, &format!("fuzz_mut_{case}.scm"));
    }
}

#[test]
fn sandboxed_compiler_and_vm_fuzz_never_panics_or_hangs() {
    let mut rng = Rng::new(0xDEAD_BEEF_9001_CAFE);
    let fragments: &[&str] = &[
        "(+ 1 2)",
        "(- 10 3)",
        "(* 2 3)",
        "(/ 1 0)",
        "(let ((x 1)) (+ x x))",
        "(lambda (x) x)",
        "(if #t 1 2)",
        "(if #f 1 (/ 1 0))",
        "(cons 1 '())",
        "(car '())",
        "(cdr 42)",
        "(list 1 2 3)",
        "(vector 1 2)",
        "(vector-ref #(10 20) 5)",
        "(string-ref \"abc\" 9)",
        "(call/cc (lambda (k) (k 7)))",
        "(guard (e (else 'caught)) (raise 'boom))",
        "(let loop ((n 0)) (loop (+ n 1)))",
        "(define-syntax m (syntax-rules () ((m x) (+ x 1))))",
        "(match '(1 2) ((list a b) (+ a b)) (_ 0))",
        "(apply + '(1 2 3))",
        "(values 1 2)",
        "(read-file \"/etc/passwd\")",
        "(getenv \"HOME\")",
        "(http-get \"http://127.0.0.1/\")",
    ];

    let sandbox = SandboxConfig::strict(5_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
    let mut engine = Engine::with_config(sandbox, JITTieringConfig::DISABLED);

    for case in 0..250 {
        let count = 1 + rng.next_usize(4);
        let mut program = String::new();
        for _ in 0..count {
            let frag = fragments[rng.next_usize(fragments.len())];
            if rng.next_usize(3) == 0 {
                program.push_str("(list ");
                program.push_str(frag);
                program.push(' ');
                program.push_str(fragments[rng.next_usize(fragments.len())]);
                program.push_str(")\n");
            } else {
                program.push_str(frag);
                program.push('\n');
            }
        }
        // Must terminate cleanly with Ok or Err (never panic, never exceed sandbox bounds).
        let _ = engine.eval_named(&program, &format!("vm_fuzz_{case}.scm"));
    }

    // Engine remains usable after fuzzing errors and sandbox trips.
    assert_eq!(engine.eval_as::<i64>("(+ 40 2)").unwrap(), 42);
}

#[test]
fn sandbox_filesystem_and_network_policy_fuzz() {
    let allowed = vec!["/tmp/macros-safe".to_string()];
    let traversal_inputs = [
        "/tmp/macros-safe/ok.scm",
        "/tmp/macros-safe/sub/../ok.scm",
        "/tmp/macros-safe/../etc/passwd",
        "/tmp/macros-safe-evil/file.scm",
        "/etc/passwd",
        "../../../etc/passwd",
        "",
        "/",
        "/tmp/macros-safe/./a/./b/../../ok.scm",
        "~",
        "~/../../etc/passwd",
    ];

    assert!(FilesystemPolicy::is_path_allowed(
        traversal_inputs[0],
        Some(&allowed)
    ));
    assert!(FilesystemPolicy::is_path_allowed(
        traversal_inputs[1],
        Some(&allowed)
    ));
    assert!(!FilesystemPolicy::is_path_allowed(
        traversal_inputs[2],
        Some(&allowed)
    ));
    assert!(!FilesystemPolicy::is_path_allowed(
        traversal_inputs[3],
        Some(&allowed)
    ));
    assert!(!FilesystemPolicy::is_path_allowed(
        traversal_inputs[4],
        Some(&allowed)
    ));
    assert!(FilesystemPolicy::is_path_allowed(
        traversal_inputs[8],
        Some(&allowed)
    ));
    for path in &traversal_inputs {
        let _ = FilesystemPolicy::canonicalize_path(path);
        let _ = FilesystemPolicy::is_path_allowed(path, Some(&allowed));
    }

    let net = NetworkPolicy {
        allow_hosts: Some(vec![
            "api.example.com".to_string(),
            "*.trusted.org".to_string(),
        ]),
        allow_schemes: vec!["https".to_string()],
        max_response_bytes: Some(1024),
        timeout_seconds: 5.0,
    };
    assert!(net.allows_url("https://api.example.com/v1/data"));
    assert!(net.allows_url("HTTPS://API.EXAMPLE.COM:443/path"));
    assert!(net.allows_url("https://sub.trusted.org/item"));
    assert!(!net.allows_url("http://api.example.com/v1/data"));
    assert!(!net.allows_url("https://trusted.org/item"));
    assert!(!net.allows_url("https://eviltrusted.org/item"));
    assert!(!net.allows_url("https://api.example.com.evil.com/"));
    assert!(!net.allows_url("file:///etc/passwd"));
    assert!(!net.allows_url("not-a-url"));
    assert!(!net.allows_url("https://"));
    assert!(!net.allows_url("https://user@evil.com/"));
    assert!(net.allows_url("https://user@api.example.com/"));
}

#[test]
fn numeric_tower_algebraic_properties() {
    let mut engine = Engine::new();
    let mut rng = Rng::new(0x0123_4567_89AB_CDEF);

    // 1. Exact integer division identities (quotient/remainder, gcd/lcm, exact-integer-sqrt)
    for _ in 0..80 {
        let a = rng.next_i64_range(-100_000, 100_000);
        let mut b = rng.next_i64_range(-10_000, 10_000);
        if b == 0 {
            b = 7;
        }
        let ok: bool = engine
            .eval_as(&format!(
                r#"
                (let* ((a {a})
                       (b {b})
                       (q (quotient a b))
                       (r (remainder a b))
                       (g (gcd a b))
                       (l (lcm a b)))
                  (and (= a (+ (* q b) r))
                       (< (abs r) (abs b))
                       (= (* g l) (abs (* a b)))))
                "#
            ))
            .unwrap();
        assert!(ok, "integer identity failed for a={a}, b={b}");

        let n = a.unsigned_abs();
        let sqrt_ok: bool = engine
            .eval_as(&format!(
                r#"
                (call-with-values (lambda () (exact-integer-sqrt {n}))
                  (lambda (s r)
                    (and (= (+ (* s s) r) {n})
                         (>= r 0)
                         (<= r (* 2 s)))))
                "#
            ))
            .unwrap();
        assert!(sqrt_ok, "exact-integer-sqrt invariant failed for n={n}");
    }

    // 2. BigInt division & exactness beyond 64-bit range
    let big_ok: bool = engine
        .eval_as(
            r#"
            (let* ((a (expt 10 45))
                   (b (+ (expt 10 20) 97))
                   (q (quotient a b))
                   (r (remainder a b)))
              (and (= a (+ (* q b) r))
                   (< (abs r) b)
                   (exact? q)
                   (exact? r)))
            "#,
        )
        .unwrap();
    assert!(big_ok);

    // 3. Rational canonicalization and field identities: (p/q) * (q/p) == 1, (+ r (- r)) == 0
    for _ in 0..60 {
        let mut p = rng.next_i64_range(-500, 500);
        if p == 0 {
            p = 3;
        }
        let q = rng.next_i64_range(1, 500);
        let rat_ok: bool = engine
            .eval_as(&format!(
                r#"
                (let* ((r (/ {p} {q}))
                       (inv (/ 1 r))
                       (num (numerator r))
                       (den (denominator r)))
                  (and (exact? r)
                       (> den 0)
                       (= (gcd num den) 1)
                       (= (* r inv) 1)
                       (= (+ r (- r)) 0)))
                "#
            ))
            .unwrap();
        assert!(rat_ok, "rational identity failed for {p}/{q}");
    }

    // 4. Exact/inexact conversion round-trips
    let conv_val = engine
        .eval("(list (exact? (inexact->exact 0.25)) (= (inexact->exact 0.25) 1/4) (inexact? (exact->inexact 1/4)))")
        .unwrap();
    assert_eq!(
        conv_val,
        SchemeValue::List(vec![
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
        ])
    );
}

#[test]
fn regression_json_rejects_non_finite_overflow_and_stringifies_safely() {
    use macros_scheme::stdlib::json::{JsonValue, parse_json, stringify_json};

    assert!(parse_json("1E3332").is_err());
    assert!(parse_json("-1e9999").is_err());
    assert_eq!(
        stringify_json(&JsonValue::Float(f64::INFINITY), false),
        "null"
    );
    assert_eq!(
        stringify_json(&JsonValue::Float(f64::NEG_INFINITY), false),
        "null"
    );
    assert_eq!(stringify_json(&JsonValue::Float(f64::NAN), false), "null");
}

#[test]
fn regression_regex_rejects_stacked_quantifiers_and_bounds_depth_and_backtracking() {
    use macros_scheme::stdlib::regex::Regex;

    // Stacked quantifiers discovered by regex_engine fuzzer must fail at compile time.
    assert!(Regex::compile(".*.**x***?*?*x{z").is_err());
    assert!(Regex::compile("a**").is_err());
    assert!(Regex::compile("a+?+").is_err());

    // Excessive nesting and repetition bounds must fail cleanly instead of overflowing stack.
    let deep_groups = format!("{}a{}", "(".repeat(128), ")".repeat(128));
    assert!(Regex::compile(&deep_groups).is_err());
    assert!(Regex::compile("a{1000000}").is_err());

    // Classic ReDoS pattern must terminate quickly under the shared step cap.
    let redos = Regex::compile("(a+)+b").unwrap();
    assert!(!redos.is_match(&"a".repeat(35)));
}

#[test]
fn regression_deep_nesting_and_infinite_macro_recursion_return_errors() {
    let mut engine = Engine::new();

    // Deeply nested quotes/quasiquotes discovered by eval_sandbox fuzzer must not stack-overflow.
    let deep_qq = format!("`{}x", "'".repeat(300));
    assert!(engine.eval_named(&deep_qq, "deep_qq.scm").is_err());

    let deep_parens = format!("{}1{}", "(".repeat(300), ")".repeat(300));
    assert!(engine.eval_named(&deep_parens, "deep_parens.scm").is_err());

    // Infinite syntax-rules recursion must error cleanly instead of overflowing the stack.
    let inf_macro = r#"
        (define-syntax loop-m
          (syntax-rules ()
            ((loop-m x) (loop-m x))))
        (loop-m 1)
    "#;
    assert!(engine.eval_named(inf_macro, "inf_macro.scm").is_err());

    // Engine remains usable afterward.
    assert_eq!(engine.eval_as::<i64>("(+ 40 2)").unwrap(), 42);
}

#[test]
fn regression_match_patterns_avoid_exponential_ast_blowup() {
    let mut engine = Engine::new();

    // 1. Valid `or` patterns with shared variable bindings and guards.
    let res: Vec<i64> = engine
        .eval_as(
            r#"
            (define (pick v)
              (match v
                ((or (cons a _) (vector a)) a)
                ((or 1 2 3) 100)
                (_ -1)))
            (define (swap-sum v)
              (match v
                ((or (cons a (cons b '())) (vector b a)) (+ (* a 10) b))
                (_ 0)))
            (list (pick '(7 . 9))
                  (pick #(11))
                  (pick 2)
                  (pick 'nope)
                  (swap-sum '(3 4))
                  (swap-sum #(4 3)))
            "#,
        )
        .unwrap();
    assert_eq!(res, vec![7, 11, 100, -1, 34, 34]);

    // 2. Mismatched variable bindings across `or` branches must error cleanly.
    assert!(
        engine
            .eval_named("(match 1 ((or (cons a _) 1) 42))", "bad_or.scm")
            .is_err()
    );

    // 3. Many sequential `(or ...)` subpatterns must expand linearly, not exponentially.
    let mut seq_or = String::from("(match (vector");
    for _ in 0..24 {
        seq_or.push_str(" 2");
    }
    seq_or.push_str(") ((vector");
    for _ in 0..24 {
        seq_or.push_str(" (or 1 2)");
    }
    seq_or.push_str(") 99) (_ 0))");
    assert_eq!(engine.eval_as::<i64>(&seq_or).unwrap(), 99);

    // 4. Many `((list x) ...)` clauses must thunk `on_fail` rather than doubling the tail.
    let mut many_lists = String::from("(match 0");
    for i in 0..32 {
        many_lists.push_str(&format!(" ((list x) (+ x {i}))"));
    }
    many_lists.push_str(" (_ 77))");
    assert_eq!(engine.eval_as::<i64>(&many_lists).unwrap(), 77);

    // 5. Many multi-fail-site arms inside a single `or` must thunk `on_fail` per arm.
    let mut big_or = String::from("(match #(99 99) ((or");
    for i in 0..24 {
        big_or.push_str(&format!(" (vector {i} {i})"));
    }
    big_or.push_str(" (vector 99 99)) 123) (_ 0))");
    assert_eq!(engine.eval_as::<i64>(&big_or).unwrap(), 123);

    // 6. Deeply nested patterns must hit expansion depth cleanly instead of hanging/overflowing.
    let deep_pat = format!(
        "(match 1 ({}x{} 1) (_ 0))",
        "(foo ".repeat(150),
        ")".repeat(150)
    );
    assert!(engine.eval_named(&deep_pat, "deep_match.scm").is_err());

    // Engine remains usable afterward.
    assert_eq!(engine.eval_as::<i64>("42").unwrap(), 42);
}

#[test]
fn regression_exact_expt_and_bigint_ops_bound_bit_length_and_skip_redundant_gcd() {
    let mut engine = Engine::new();

    // Trivial exact bases with huge exponents must return in O(1).
    assert_eq!(engine.eval_as::<i64>("(expt 0 1000000000)").unwrap(), 0);
    assert_eq!(engine.eval_as::<i64>("(expt 1 1000000000)").unwrap(), 1);
    assert_eq!(engine.eval_as::<i64>("(expt -1 1000000000)").unwrap(), 1);
    assert_eq!(engine.eval_as::<i64>("(expt -1 1000000001)").unwrap(), -1);
    assert_eq!(engine.eval_as::<i64>("(expt 5/31 0)").unwrap(), 1);
    assert!(engine.eval("(expt 0 -1000000000)").is_err());

    // Valid exact rational exponentiation works and preserves reduced canonical sign.
    assert_eq!(
        engine.eval("(expt 5/31 3)").unwrap().to_string(),
        "125/29791"
    );
    assert_eq!(
        engine.eval("(expt -5/31 -3)").unwrap().to_string(),
        "-29791/125"
    );

    // Exact inputs discovered by `eval_jit` fuzzer must fail fast instead of hanging in
    // O(n^2) BigInt multiplication or redundant Rational GCD.
    assert!(engine.eval("(expt 5/31 260040)").is_err());
    assert!(engine.eval("(expt 31/66 166669)").is_err());
    assert!(engine.eval("(expt 104/31 260040)").is_err());
    assert!(engine.eval("(expt 5544357680393158423 554438)").is_err());

    // Repeated squaring must hit the exact bit-length cap instead of hanging.
    let repeated_square = r#"
        (let loop ((i 0) (x 3))
          (if (= i 25) x (loop (+ i 1) (* x x))))
    "#;
    assert!(engine.eval(repeated_square).is_err());

    // Huge digit strings passed to `string->number` must return `#f` quickly.
    let huge_digits = engine
        .eval(r#"(string->number (make-string 100000 #\9))"#)
        .unwrap();
    assert_eq!(huge_digits, SchemeValue::Bool(false));

    // Engine remains usable afterward.
    assert_eq!(engine.eval_as::<i64>("42").unwrap(), 42);
}
