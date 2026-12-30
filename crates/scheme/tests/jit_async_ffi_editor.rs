use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use std::thread;
use std::time::Duration;

use macros_scheme::{
    AsyncEngine, Engine, JITTieringConfig, SandboxConfig, SchemeError, SchemeFunction, SchemeValue,
    UserData,
};

/// Minimal zero-dependency `block_on` executor for testing `AsyncEngine` futures.
fn block_on<F: Future>(fut: F) -> F::Output {
    fn clone_waker(_: *const ()) -> RawWaker {
        RawWaker::new(std::ptr::null(), &VTABLE)
    }
    fn noop(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, noop, noop, noop);

    // SAFETY: No-op vtable waker with null data pointer is trivially valid for polling in a test loop.
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

struct AsyncDelayVal {
    polled: bool,
    value: i64,
}

impl Future for AsyncDelayVal {
    type Output = Result<SchemeValue, SchemeError>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if !self.polled {
            self.polled = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(Ok(SchemeValue::Int(self.value)))
        }
    }
}

#[test]
fn arm64_tiered_jit_osr_overflow_deopt_and_invalidation() {
    let mut engine = Engine::with_config(
        SandboxConfig::default(),
        JITTieringConfig {
            enabled: true,
            compile_threshold: 10,
        },
    );

    // Tier 1: Fixnum loop & recursive fib + OSR
    let sum: i64 = engine
        .eval_as(
            r#"
            (let loop ((i 1) (acc 0))
              (if (> i 5000) acc (loop (+ i 1) (+ acc i))))
            "#,
        )
        .unwrap();
    assert_eq!(sum, 5000 * 5001 / 2);

    let fib20: i64 = engine
        .eval_as(
            r#"
            (define (fib n)
              (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
            (fib 20)
            "#,
        )
        .unwrap();
    assert_eq!(fib20, 6765);

    // Tier 1 overflow deoptimization -> exact BigInt
    let big = engine
        .eval(
            r#"
            (define (mul-pow n acc)
              (if (= n 0) acc (mul-pow (- n 1) (* acc 1000000))))
            (mul-pow 15 1)
            "#,
        )
        .unwrap();
    assert_eq!(big.to_string(), format!("1{}", "0".repeat(90)));

    // Tier 2: Float64 loop
    let fsum: f64 = engine
        .eval_as(
            r#"
            (define (fsum n acc)
              (if (<= n 0.0) acc (fsum (- n 1.0) (+ acc 0.5))))
            (fsum 200.0 0.0)
            "#,
        )
        .unwrap();
    assert!((fsum - 100.0).abs() < 1e-9);

    // Tier 3: Guarded Value list-sum loop (`car`/`cdr`/`null?`)
    let lsum: i64 = engine
        .eval_as(
            r#"
            (define (sum-list xs acc)
              (if (null? xs) acc (sum-list (cdr xs) (+ acc (car xs)))))
            (sum-list (range 1 2001) 0)
            "#,
        )
        .unwrap();
    assert_eq!(lsum, 2000 * 2001 / 2);

    // Global redefinition invalidates speculated JIT code
    let redefined: i64 = engine
        .eval_as(
            r#"
            (define (f n) (if (<= n 0) 0 (+ 1 (f (- n 1)))))
            (f 30)
            (set! f (lambda (n) (* n 10)))
            (f 7)
            "#,
        )
        .unwrap();
    assert_eq!(redefined, 70);

    // Tier 2: Non-tail recursive Float64 + IEEE-754 NaN comparison semantics
    let ffib: f64 = engine
        .eval_as(
            r#"
            (define (ffib n)
              (if (< n 2.0) n (+ (ffib (- n 1.0)) (ffib (- n 2.0)))))
            (ffib 14.0)
            "#,
        )
        .unwrap();
    assert!((ffib - 377.0).abs() < 1e-9);

    let nan_checks: Vec<bool> = engine
        .eval_as(
            r#"
            (define (cmp-lt a b) (if (< a b) 1.0 0.0))
            (define (cmp-le a b) (if (<= a b) 1.0 0.0))
            (define (cmp-gt a b) (if (> a b) 1.0 0.0))
            (define (cmp-ge a b) (if (>= a b) 1.0 0.0))
            (define (cmp-eq a b) (if (= a b) 1.0 0.0))
            (let loop ((i 0))
              (when (< i 20)
                (cmp-lt 1.0 2.0)
                (cmp-le 1.0 2.0)
                (cmp-gt 2.0 1.0)
                (cmp-ge 2.0 1.0)
                (cmp-eq 1.0 1.0)
                (loop (+ i 1))))
            (list
              (= (cmp-lt +nan.0 1.0) 0.0)
              (= (cmp-le +nan.0 1.0) 0.0)
              (= (cmp-gt +nan.0 1.0) 0.0)
              (= (cmp-ge +nan.0 1.0) 0.0)
              (= (cmp-eq +nan.0 +nan.0) 0.0)
              (= (cmp-eq 3.0 3.0) 1.0))
            "#,
        )
        .unwrap();
    assert_eq!(nan_checks, vec![true, true, true, true, true, true]);

    // Tier 3: Guarded Value deopt when encountering a non-fixnum element in a hot list loop
    let mixed_sum: f64 = engine.eval_as("(sum-list '(1 2 3.5 4) 0)").unwrap();
    assert!((mixed_sum - 10.5).abs() < 1e-9);

    let stats = engine.jit_statistics();
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    {
        assert!(stats.jit_memory_available);
        assert!(
            stats.compiled_functions >= 3,
            "expected >=3 JIT functions, got {stats:?}"
        );
        assert!(
            stats.native_invocations > 0,
            "expected native invocations, got {stats:?}"
        );
        assert!(stats.osr_entries > 0, "expected OSR entries, got {stats:?}");
    }
    let _ = stats;
}

#[test]
fn cancellation_token_interrupts_tight_jit_and_vm_loops() {
    let mut engine = Engine::with_config(
        SandboxConfig::default(),
        JITTieringConfig {
            enabled: true,
            compile_threshold: 5,
        },
    );
    let token = engine.cancellation_token();

    let handle = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        token.cancel();
    });

    let res = engine.eval("(let loop ((i 0)) (loop (+ i 1)))");
    handle.join().unwrap();
    assert!(matches!(res, Err(SchemeError::Cancelled)));
}

#[test]
fn cooperative_async_engine_suspension_and_time_slicing() {
    let mut async_engine =
        AsyncEngine::with_config(SandboxConfig::default(), JITTieringConfig::DISABLED);
    async_engine.set_yield_interval(Some(500));

    async_engine.register_async_fn("fetch-score", Some("Async score lookup"), |args| {
        let id = args.first().and_then(SchemeValue::as_int).unwrap_or(0);
        AsyncDelayVal {
            polled: false,
            value: id * 10,
        }
    });

    let total: i64 = block_on(async_engine.eval_async_as(
        r#"
        (let loop ((i 1) (acc 0))
          (if (> i 5)
              acc
              (loop (+ i 1) (+ acc (fetch-score i)))))
        "#,
    ))
    .unwrap();
    assert_eq!(total, 150);
    assert_eq!(async_engine.async_suspension_count(), 5);

    // Time-slicing yields cooperatively on CPU-heavy loops
    let cpu_res: i64 = block_on(async_engine.eval_async_as(
        r#"
        (let loop ((i 0) (acc 0))
          (if (>= i 2000) acc (loop (+ i 1) (+ acc 1))))
        "#,
    ))
    .unwrap();
    assert_eq!(cpu_res, 2000);
    assert!(async_engine.cooperative_yield_count() > 0);
}

struct EditorBuffer {
    name: String,
    cursor: AtomicI64,
}

impl UserData for EditorBuffer {
    fn type_name() -> &'static str {
        "editor-buffer"
    }
    fn scheme_type_name(&self) -> &'static str {
        "editor-buffer"
    }
    fn scheme_display(&self) -> String {
        format!("#<editor-buffer:{}>", self.name)
    }
}

#[test]
fn ergonomic_ffi_userdata_gc_rooted_callbacks_and_introspection() {
    // Trusted host-script context (FFI editor bridge, stdio capture).
    let mut engine = Engine::new_unrestricted();

    // Typed register_fn (infallible + fallible Result)
    engine
        .register_fn_with_doc(
            "greet",
            "Greets someone N times.",
            |name: String, times: usize| vec![format!("Hi {name}!"); times].join(" "),
        )
        .register_fn("safe-div", |a: i64, b: i64| -> Result<i64, String> {
            if b == 0 {
                Err("division by zero".to_string())
            } else {
                Ok(a / b)
            }
        });

    let g: String = engine.eval_as(r#"(greet "Kyle" 2)"#).unwrap();
    assert_eq!(g, "Hi Kyle! Hi Kyle!");
    assert_eq!(engine.eval_as::<i64>("(safe-div 20 4)").unwrap(), 5);
    assert!(engine.eval("(safe-div 20 0)").is_err());

    // Custom UserData + register_type + register_method
    engine
        .register_type::<EditorBuffer>()
        .register_method::<EditorBuffer, _, _>("buffer-name", None, |buf: &EditorBuffer| {
            buf.name.clone()
        })
        .register_method::<EditorBuffer, _, _>(
            "buffer-move!",
            None,
            |buf: &EditorBuffer, delta: i64| buf.cursor.fetch_add(delta, Ordering::SeqCst) + delta,
        );

    let buf = SchemeValue::custom(EditorBuffer {
        name: "main.rs".to_string(),
        cursor: AtomicI64::new(10),
    });
    engine.define("*buf*", buf).unwrap();

    let buf_res = engine
        .eval(r#"(list (editor-buffer? *buf*) (buffer-name *buf*) (buffer-move! *buf* 5))"#)
        .unwrap();
    assert_eq!(buf_res.to_string(), "(#t \"main.rs\" 15)");

    // GC-rooted SchemeFunction surviving aggressive GC cycles
    let callback: SchemeFunction = engine
        .eval_as(
            r#"
            (let ((offset 100))
              (lambda (x)
                "Adds 100 to x."
                (+ x offset)))
            "#,
        )
        .unwrap();
    assert_eq!(callback.docstring(), Some("Adds 100 to x."));

    // Allocate garbage and force GC multiple times — callback + captured env must survive!
    let _ = engine.eval("(range 1 5000)").unwrap();
    engine.collect_garbage();
    engine.collect_garbage();

    let cb_out: i64 = engine
        .call_fn_as(&callback, &[SchemeValue::Int(23)])
        .unwrap();
    assert_eq!(cb_out, 123);

    // Self-documenting introspection & Unicode identifiers
    engine
        .eval_named(
            r#"
            (define (π-area r)
              "Computes approximate circle area."
              (* 3.14159 r r))
            "#,
            "geometry.scm",
        )
        .unwrap();

    let info = engine.describe("π-area").unwrap();
    assert_eq!(info.kind, "procedure");
    assert_eq!(
        info.docstring.as_deref(),
        Some("Computes approximate circle area.")
    );
    assert_eq!(
        info.source_span.as_ref().map(|s| s.source_name.as_str()),
        Some("geometry.scm")
    );
    assert!(engine.apropos("π-").contains(&"π-area".to_string()));
    assert_eq!(
        engine
            .eval_as::<String>(r#"(procedure-doc greet)"#)
            .unwrap(),
        "Greets someone N times."
    );

    // Rich Rust/Steel-style caret error diagnostics with stack backtrace (non-tail outer frame)
    let err = engine
        .eval_named(
            "(define (inner x) (+ x \"oops\"))\n(define (outer) (+ 1 (inner 1)))\n(outer)",
            "demo.scm",
        )
        .unwrap_err();
    let diag = engine.format_error(&err);
    assert!(diag.contains("error: Type error"), "diag was:\n{diag}");
    assert!(diag.contains("demo.scm:1:"), "diag was:\n{diag}");
    assert!(diag.contains("^^^"), "diag was:\n{diag}");
    assert!(diag.contains("stack backtrace:"), "diag was:\n{diag}");
    assert!(diag.contains("inner"), "diag was:\n{diag}");
    assert!(diag.contains("outer"), "diag was:\n{diag}");

    // Disassembly smoke test
    let dis = engine.disassemble("(lambda (x) (+ x 1))").unwrap();
    assert!(dis.contains("Add2"));

    // Output handler capture
    let captured = Arc::new(std::sync::Mutex::new(String::new()));
    let cap_clone = Arc::clone(&captured);
    engine.set_output_handler(Some(Box::new(move |s| {
        cap_clone.lock().unwrap().push_str(s);
    })));
    engine
        .eval(r#"(display "hello ") (displayln "macros")"#)
        .unwrap();
    assert_eq!(*captured.lock().unwrap(), "hello macros\n");
}

#[test]
fn engine_and_async_engine_are_send_and_heap_objects_are_compact() {
    fn assert_send<T: Send>() {}
    assert_send::<Engine>();
    assert_send::<AsyncEngine>();
    assert_send::<SchemeValue>();
    assert_send::<SchemeFunction>();
    assert_send::<macros_scheme::UserDataBox>();
    assert_send::<macros_scheme::CancellationToken>();

    assert_eq!(std::mem::size_of::<macros_scheme::value::Value>(), 8);
    assert!(
        std::mem::size_of::<macros_scheme::value::heap_objects::HeapObject>() <= 32,
        "HeapObject grew beyond 32 bytes: {}",
        std::mem::size_of::<macros_scheme::value::heap_objects::HeapObject>()
    );
    assert!(
        std::mem::size_of::<macros_scheme::UserDataBox>() <= 24,
        "UserDataBox grew beyond 24 bytes: {}",
        std::mem::size_of::<macros_scheme::UserDataBox>()
    );

    // Actually move a live Engine across an OS thread boundary and evaluate on the worker thread.
    let mut engine = Engine::new();
    engine
        .register_fn("host-add", |a: i64, b: i64| a + b)
        .register_fn("str-len-ref", |s: &str| s.len())
        .register_fn("str-repeat-ref", |s: &str, n: usize| s.repeat(n))
        .register_type::<EditorBuffer>()
        .register_method::<EditorBuffer, _, _>(
            "buf-starts-with?",
            None,
            |b: &EditorBuffer, p: &str| b.name.starts_with(p),
        );
    engine.eval("(define base 40)").unwrap();
    engine
        .define(
            "*b*",
            SchemeValue::custom(EditorBuffer {
                name: "editor.rs".to_string(),
                cursor: AtomicI64::new(0),
            }),
        )
        .unwrap();

    let (num_res, str_res, method_res, cb_res) = thread::spawn(move || {
        let n = engine.eval_as::<i64>("(host-add base 2)").unwrap();
        let s = engine
            .eval_as::<String>(r#"(str-repeat-ref "ab" (str-len-ref "xyz"))"#)
            .unwrap();
        let m = engine
            .eval_as::<bool>(r#"(buf-starts-with? *b* "edit")"#)
            .unwrap();

        let hook: SchemeFunction = engine.eval_as("(lambda (a b) (+ a b))").unwrap();
        let cb: i64 = engine.call_fn_2(&hook, 19i64, 23i64).unwrap();
        (n, s, m, cb)
    })
    .join()
    .unwrap();
    assert_eq!(num_res, 42);
    assert_eq!(str_res, "ababab");
    assert!(method_res);
    assert_eq!(cb_res, 42);
}

#[test]
fn dead_jit_code_pages_are_reclaimed_by_gc_and_hash_borrowed_lookup_works() {
    let mut engine = Engine::with_config(
        SandboxConfig::default(),
        JITTieringConfig {
            enabled: true,
            compile_threshold: 5,
        },
    );

    // Compile a transient function into JIT memory, overwrite it, and trigger GC.
    engine
        .eval(
            r#"
            (define (ephemeral x) (+ x 1))
            (let loop ((i 0) (acc 0))
              (if (< i 20) (loop (+ i 1) (ephemeral acc)) acc))
            "#,
        )
        .unwrap();
    engine.eval("(set! ephemeral #f)").unwrap();
    engine.collect_garbage();

    // Ensure further evaluations and string/numeric hash lookups work cleanly.
    let res: (bool, i64) = (
        engine
            .eval_as(
                r#"
                (let ((m (hash "alpha" 10 "beta" 20 99 30)))
                  (and (= (hash-ref m "alpha") 10)
                       (= (hash-try-get m "beta") 20)
                       (not (hash-try-get m "missing"))
                       (hash-contains? m "alpha")
                       (not (hash-contains? (hash-remove m "alpha") "alpha"))
                       (= (hash-ref m 99) 30)))
                "#,
            )
            .unwrap(),
        engine
            .eval_as(
                r#"
                (and (string=? (substring "hello world" 0 5) "hello")
                     (string=? (substring "αβγδε" 1 4) "βγδ")
                     (= (string-length "macros") 6)
                     (char=? (string-ref "macros" 2) #\c)
                     (begin (+ 1 2 3 4 5)))
                "#,
            )
            .unwrap(),
    );
    assert!(res.0);
    assert_eq!(res.1, 15);
}
