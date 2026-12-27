use std::time::Instant;

use macros_scheme::{Engine, JITTieringConfig, SandboxConfig};

#[test]
fn benchmark_interpreter_vs_jit_numeric_and_guarded_workloads() {
    let jit_cfg = JITTieringConfig {
        enabled: true,
        compile_threshold: 10,
    };

    let mut interp = Engine::with_config(SandboxConfig::default(), JITTieringConfig::DISABLED);
    let mut jitted = Engine::with_config(SandboxConfig::default(), jit_cfg);

    // 1. Recursive Fibonacci (Fixnum JIT tier)
    let fib_src = r#"
        (define (fib n)
          (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
    "#;
    interp.eval(fib_src).unwrap();
    jitted.eval(fib_src).unwrap();

    let t0 = Instant::now();
    let interp_fib: i64 = interp.eval_as("(fib 20)").unwrap();
    let interp_fib_us = t0.elapsed().as_micros();

    let t1 = Instant::now();
    let jit_fib: i64 = jitted.eval_as("(fib 20)").unwrap();
    let jit_fib_us = t1.elapsed().as_micros();

    assert_eq!(interp_fib, 6765);
    assert_eq!(jit_fib, 6765);

    // 2. Tight fixnum loop (triggers OSR on ARM64)
    let loop_src = r#"
        (define (sum-loop n)
          (let loop ((i 0) (acc 0))
            (if (< i n) (loop (+ i 1) (+ acc i)) acc)))
    "#;
    interp.eval(loop_src).unwrap();
    jitted.eval(loop_src).unwrap();

    let t2 = Instant::now();
    let interp_sum: i64 = interp.eval_as("(sum-loop 5000)").unwrap();
    let interp_sum_us = t2.elapsed().as_micros();

    let t3 = Instant::now();
    let jit_sum: i64 = jitted.eval_as("(sum-loop 5000)").unwrap();
    let jit_sum_us = t3.elapsed().as_micros();

    assert_eq!(interp_sum, 12_497_500);
    assert_eq!(jit_sum, 12_497_500);

    // 3. Float64 arithmetic loop (Float64 JIT tier)
    let float_src = r#"
        (define (harmonic n)
          (let loop ((i 1.0) (acc 0.0))
            (if (<= i n)
                (loop (+ i 1.0) (+ acc (/ 1.0 i)))
                acc)))
    "#;
    interp.eval(float_src).unwrap();
    jitted.eval(float_src).unwrap();

    let interp_h: f64 = interp.eval_as("(harmonic 2000.0)").unwrap();
    let jit_h: f64 = jitted.eval_as("(harmonic 2000.0)").unwrap();
    assert!((interp_h - jit_h).abs() < 1e-10);

    // 4. Guarded Value tier (pair traversal summing a list)
    let list_src = r#"
        (define (make-list n)
          (let loop ((i n) (acc '()))
            (if (= i 0) acc (loop (- i 1) (cons i acc)))))
        (define (sum-list xs)
          (let loop ((cur xs) (acc 0))
            (if (null? cur) acc (loop (cdr cur) (+ acc (car cur))))))
        (define big-xs (make-list 500))
    "#;
    interp.eval(list_src).unwrap();
    jitted.eval(list_src).unwrap();

    let mut interp_list_sum = 0;
    let mut jit_list_sum = 0;
    for _ in 0..25 {
        interp_list_sum = interp.eval_as::<i64>("(sum-list big-xs)").unwrap();
        jit_list_sum = jitted.eval_as::<i64>("(sum-list big-xs)").unwrap();
    }
    assert_eq!(interp_list_sum, 125_250);
    assert_eq!(jit_list_sum, 125_250);

    let stats = jitted.jit_statistics();
    if stats.jit_memory_available {
        assert!(
            stats.compiled_functions >= 2,
            "expected JIT compilation on ARM64, got: {stats:?} (fib: interp={interp_fib_us}us jit={jit_fib_us}us, loop: interp={interp_sum_us}us jit={jit_sum_us}us)"
        );
        assert!(
            stats.native_invocations > 0 || stats.osr_entries > 0,
            "expected native JIT invocations or OSR entries, got: {stats:?}"
        );
    }
}

#[test]
fn benchmark_gc_allocation_and_reclamation_throughput() {
    let mut engine = Engine::new();

    // Allocate many short-lived cons lists, strings, and vectors across loops, then trigger GC.
    let result: i64 = engine
        .eval_as(
            r#"
            (define (churn rounds)
              (let loop ((r 0) (total 0))
                (if (= r rounds)
                    total
                    (let* ((xs (list r (+ r 1) (+ r 2) (+ r 3) (+ r 4)))
                           (v (vector r (+ r 1) (+ r 2)))
                           (s (string-append "item-" (number->string r))))
                      (loop (+ r 1) (+ total (car xs) (vector-ref v 1) (string-length s)))))))
            (churn 4000)
            "#,
        )
        .unwrap();
    assert!(result > 0);

    let before_gc = engine.heap_statistics();
    engine.collect_garbage();
    let after_gc = engine.heap_statistics();

    assert!(
        after_gc.collections_count >= 1,
        "expected at least one GC cycle: {after_gc:?}"
    );
    assert!(
        after_gc.live_objects <= before_gc.live_objects,
        "live objects should not grow after GC: before={before_gc:?}, after={after_gc:?}"
    );
    assert!(
        after_gc.estimated_bytes <= before_gc.estimated_bytes,
        "estimated heap bytes should not grow after GC: before={before_gc:?}, after={after_gc:?}"
    );
}

#[test]
fn benchmark_editor_ffi_dispatch_and_engine_startup() {
    use macros_scheme::{SchemeValue, UserData};
    use std::sync::atomic::{AtomicI64, Ordering};

    struct BenchBuffer {
        cursor: AtomicI64,
    }
    impl UserData for BenchBuffer {
        fn type_name() -> &'static str {
            "bench-buffer"
        }
        fn scheme_type_name(&self) -> &'static str {
            "bench-buffer"
        }
    }

    // 1. Cold Engine::new() startup (exercising cached expanded prelude)
    let _warm = Engine::new();
    let t_start = Instant::now();
    for _ in 0..10 {
        let _e = Engine::new();
    }
    let startup_us = t_start.elapsed().as_micros() / 10;

    // 2. Host FFI dispatch throughput (direct VM decoding, zero-copy `&str`, zero-alloc stack args)
    let mut engine = Engine::new();
    engine
        .register_type::<BenchBuffer>()
        .register_fn("add-ints", |a: i64, b: i64| a + b)
        .register_fn("str-len-host", |s: &str| s.len() as i64)
        .register_method::<BenchBuffer, _, _>("buf-advance!", None, |b: &BenchBuffer, n: i64| {
            b.cursor.fetch_add(n, Ordering::Relaxed) + n
        });
    engine
        .define(
            "*buf*",
            SchemeValue::custom(BenchBuffer {
                cursor: AtomicI64::new(0),
            }),
        )
        .unwrap();

    let t_ffi = Instant::now();
    let total: i64 = engine
        .eval_as(
            r#"
            (let loop ((i 0) (acc 0))
              (if (= i 10000)
                  acc
                  (loop (+ i 1)
                        (+ acc (add-ints i 1) (buf-advance! *buf* 1) (str-len-host "macros")))))
            "#,
        )
        .unwrap();
    let ffi_us = t_ffi.elapsed().as_micros();

    // 3. Rust -> Scheme typed callback throughput (`call_fn_1`, zero `SchemeValue`)
    let hook: macros_scheme::SchemeFunction = engine.eval_as("(lambda (x) (+ x 1))").unwrap();
    let t_cb = Instant::now();
    let mut cb_acc = 0i64;
    for i in 0..10_000i64 {
        cb_acc += engine.call_fn_1::<i64, i64>(&hook, i).unwrap();
    }
    let cb_us = t_cb.elapsed().as_micros();

    assert!(total > 0);
    assert!(cb_acc > 0);
    eprintln!(
        "Editor benchmark: Engine::new() avg={startup_us}us, 30k FFI calls={ffi_us}us, 10k call_fn_1={cb_us}us"
    );
}
