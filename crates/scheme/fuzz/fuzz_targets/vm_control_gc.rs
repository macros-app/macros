#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use macros_scheme::{Engine, JITTieringConfig, SandboxCapabilities, SandboxConfig, SchemeValue};

#[derive(Arbitrary, Debug)]
enum ControlStmt {
    CallCcEscape {
        val: i8,
        nested_wind: bool,
    },
    CallCcReenter {
        max_reentries: u8,
        with_wind: bool,
    },
    ResetShift {
        variant: u8,
        arg: i8,
        nested: bool,
    },
    GuardRaise {
        continuable: bool,
        catch_kind: u8,
        payload: i8,
        inside_wind: bool,
    },
    Parameterize {
        v1: i8,
        v2: i8,
        escape_cc: bool,
    },
    MultipleValues {
        a: i8,
        b: i8,
        c: i8,
    },
    MatchDerived {
        subject_kind: u8,
        a: i8,
        b: i8,
    },
    StructAndRecord {
        x: i8,
        y: i8,
        mutate: bool,
    },
    DoAndCaseLambda {
        iters: u8,
        arg_count: u8,
    },
    GcChurn {
        alloc_iters: u8,
        keep_closures: bool,
        keep_hash: bool,
    },
    DelayForce {
        a: i8,
        b: i8,
    },
}

#[derive(Arbitrary, Debug)]
struct FuzzProgram {
    gc_threshold_kb: u8,
    enable_jit: bool,
    stmts: Vec<ControlStmt>,
    raw_tail: String,
}

fn render_stmt(stmt: &ControlStmt, idx: usize) -> String {
    match stmt {
        ControlStmt::CallCcEscape { val, nested_wind } => {
            if *nested_wind {
                format!(
                    "(let ((log '())) \
                       (let ((r (call/cc (lambda (k) \
                         (dynamic-wind \
                           (lambda () (set! log (cons 'in log))) \
                           (lambda () (k {val})) \
                           (lambda () (set! log (cons 'out log)))))))) \
                         (list r log)))"
                )
            } else {
                format!("(call/cc (lambda (k) (+ 1 (k {val}))))")
            }
        }
        ControlStmt::CallCcReenter {
            max_reentries,
            with_wind,
        } => {
            let limit = 1 + (*max_reentries % 4);
            if *with_wind {
                format!(
                    "(let ((saved #f) (count 0) (log '())) \
                       (let ((v (call/cc (lambda (k) \
                         (dynamic-wind \
                           (lambda () (set! log (cons 'b log))) \
                           (lambda () (set! saved k) count) \
                           (lambda () (set! log (cons 'a log)))))))) \
                         (set! count (+ count 1)) \
                         (if (< count {limit}) (saved count) (list v count log))))"
                )
            } else {
                format!(
                    "(let ((saved #f) (n 0)) \
                       (let ((v (call/cc (lambda (k) (set! saved k) 0)))) \
                         (set! n (+ n 1)) \
                         (if (< n {limit}) (saved (+ v 1)) v)))"
                )
            }
        }
        ControlStmt::ResetShift {
            variant,
            arg,
            nested,
        } => {
            let inner = match variant % 4 {
                0 => format!("(+ 1 (shift k (k (k {arg}))))"),
                1 => format!("(+ 10 (shift k {arg}))"),
                2 => format!("(let ((f (shift k k))) (+ f {arg}))"),
                _ => format!("(list 'a (shift k (cons 'b (k (list {arg})))))"),
            };
            if *nested {
                format!("(reset (+ 2 (reset {inner})))")
            } else {
                format!("(reset {inner})")
            }
        }
        ControlStmt::GuardRaise {
            continuable,
            catch_kind,
            payload,
            inside_wind,
        } => {
            let raise_op = if *continuable {
                "raise-continuable"
            } else {
                "raise"
            };
            let body = if *inside_wind {
                format!(
                    "(let ((w 0)) \
                       (dynamic-wind \
                         (lambda () (set! w (+ w 1))) \
                         (lambda () (+ 1 ({raise_op} {payload}))) \
                         (lambda () (set! w (+ w 10)))))"
                )
            } else {
                format!("(+ 1 ({raise_op} {payload}))")
            };
            match catch_kind % 3 {
                0 => format!("(guard (e ((number? e) (+ e 100)) (else -1)) {body})"),
                1 => format!(
                    "(with-exception-handler (lambda (e) (if (number? e) (+ e 5) 0)) (lambda () {body}))"
                ),
                _ => format!("(guard (e ((string? e) 0) (else (list 'caught e))) {body})"),
            }
        }
        ControlStmt::Parameterize { v1, v2, escape_cc } => {
            if *escape_cc {
                format!(
                    "(let ((p (make-parameter {v1}))) \
                       (let ((r (call/cc (lambda (k) \
                         (parameterize ((p {v2})) (k (p))))))) \
                         (list r (p))))"
                )
            } else {
                format!(
                    "(let ((p (make-parameter {v1}))) \
                       (list (p) (parameterize ((p {v2})) (p)) (p)))"
                )
            }
        }
        ControlStmt::MultipleValues { a, b, c } => format!(
            "(let-values (((x y z) (values {a} {b} {c}))) \
               (call-with-values (lambda () (values (+ x y) (- y z))) list))"
        ),
        ControlStmt::MatchDerived { subject_kind, a, b } => {
            let subj = match subject_kind % 5 {
                0 => format!("(list {a} {b} (+ {a} {b}))"),
                1 => format!("#({a} {b})"),
                2 => format!("'(tag {a} . {b})"),
                3 => format!("{a}"),
                _ => format!("(list (list {a}) (list {b}))"),
            };
            format!(
                "(match {subj} \
                   ((list x y z) #:when (> x 0) (+ x y z)) \
                   ((list x y ...) (length y)) \
                   (#(u v) (+ u v)) \
                   (`(tag ,k . ,v) (- k v)) \
                   (n #:when (number? n) (* n 2)) \
                   (_ 0))"
            )
        }
        ControlStmt::StructAndRecord { x, y, mutate } => {
            let name = format!("pt{idx}");
            let rec = format!("rc{idx}");
            let mut_step = if *mutate {
                format!("(set-{name}-x! s (+ ({name}-x s) 1)) ({rec}-set-b! r {x})")
            } else {
                String::new()
            };
            format!(
                "(begin \
                   (struct {name} (x y) #:transparent #:mutable) \
                   (define-record-type <{rec}> (make-{rec} a b) {rec}? (a {rec}-a) (b {rec}-b {rec}-set-b!)) \
                   (let ((s ({name} {x} {y})) (r (make-{rec} {x} {y}))) \
                     {mut_step} \
                     (match s (({name} a b) (+ a b ({rec}-a r) ({rec}-b r))))))"
            )
        }
        ControlStmt::DoAndCaseLambda { iters, arg_count } => {
            let n = (*iters % 12) as i64;
            let call = match arg_count % 3 {
                0 => "(cl)",
                1 => "(cl 7)",
                _ => "(cl 3 4)",
            };
            format!(
                "(let ((cl (case-lambda (() 0) ((x) (* x 2)) ((x y) (+ x y))))) \
                   (+ {call} (do ((i 0 (+ i 1)) (acc 0 (+ acc i))) ((>= i {n}) acc))))"
            )
        }
        ControlStmt::GcChurn {
            alloc_iters,
            keep_closures,
            keep_hash,
        } => {
            let n = 4 + (*alloc_iters % 24) as i64;
            let closure_expr = if *keep_closures {
                "(lambda (z) (+ z i))"
            } else {
                "(vector i (+ i 1) (+ i 2))"
            };
            let hash_expr = if *keep_hash {
                "(hash-set! h i (list i (make-string 16 #\\a)))"
            } else {
                "0"
            };
            format!(
                "(let ((h (make-hash)) (xs '())) \
                   (do ((i 0 (+ i 1))) ((>= i {n}) (length xs)) \
                     (set! xs (cons {closure_expr} xs)) \
                     {hash_expr}))"
            )
        }
        ControlStmt::DelayForce { a, b } => {
            format!("(let ((p (delay (+ {a} {b})))) (+ (force p) (force p)))")
        }
    }
}

fuzz_target!(|prog: FuzzProgram| {
    let sandbox = SandboxConfig::strict(25_000, 2 * 1024 * 1024, 96, SandboxCapabilities::NONE);
    let jit = if prog.enable_jit {
        JITTieringConfig {
            enabled: true,
            compile_threshold: 2,
        }
    } else {
        JITTieringConfig::DISABLED
    };
    let mut engine = Engine::with_config(sandbox, jit);

    // Low GC threshold (2..34 KiB) forces repeated mark-and-sweep cycles while
    // continuations, winders, closures, upvalues, and hash maps are live.
    let gc_thresh = 2048 + usize::from(prog.gc_threshold_kb % 32) * 1024;
    engine.set_gc_threshold_bytes(gc_thresh);

    let mut src = String::from("(begin\n");
    for (idx, stmt) in prog.stmts.iter().take(10).enumerate() {
        src.push_str(&render_stmt(stmt, idx));
        src.push('\n');
    }
    if !prog.raw_tail.is_empty() {
        let tail: String = prog.raw_tail.chars().take(256).collect();
        src.push_str(&tail);
        src.push('\n');
    }
    src.push(')');

    let _ = engine.eval_named(&src, "fuzz_control_gc.scm");

    // Explicit GC sweep + liveness check after arbitrary control-flow / error exits.
    engine.collect_garbage();
    let stats = engine.heap_statistics();
    assert!(stats.live_objects > 0);
    assert_eq!(engine.eval("42").ok(), Some(SchemeValue::Int(42)));
});
