use macros_scheme::{Engine, SchemeValue};

#[test]
fn exact_numeric_tower_bigint_and_rational() {
    let mut engine = Engine::new();

    // Exact rational arithmetic
    assert_eq!(engine.eval("(+ 1/3 1/6)").unwrap().to_string(), "1/2");
    assert_eq!(engine.eval("(* 2/3 3/4)").unwrap().to_string(), "1/2");
    assert_eq!(engine.eval("(+ 1/2 1/2)").unwrap(), SchemeValue::Int(1));
    assert_eq!(
        engine.eval("(numerator -6/9)").unwrap(),
        SchemeValue::Int(-2)
    );
    assert_eq!(
        engine.eval("(denominator -6/9)").unwrap(),
        SchemeValue::Int(3)
    );

    // Exact BigInt factorial 50!
    let fact50 = engine
        .eval(
            r#"
            (define (fact n)
              (let loop ((k n) (acc 1))
                (if (<= k 1) acc (loop (- k 1) (* acc k)))))
            (fact 50)
            "#,
        )
        .unwrap();
    assert_eq!(
        fact50.to_string(),
        "30414093201713378043612608166064768844377641568960512000000000000"
    );

    // gcd, lcm, exact-integer-sqrt, truncate/, floor/, inexact->exact
    let multi: Vec<i64> = engine
        .eval_as(
            r#"
            (let-values (((q r) (floor/ -7 3))
                         ((s rem) (exact-integer-sqrt 50)))
              (list q r s rem (gcd 48 18) (lcm 12 18)))
            "#,
        )
        .unwrap();
    assert_eq!(multi, vec![-3, 2, 7, 1, 6, 36]);

    assert_eq!(
        engine.eval("(inexact->exact 0.25)").unwrap().to_string(),
        "1/4"
    );
    assert_eq!(engine.eval("(round 5/2)").unwrap(), SchemeValue::Int(2));
    assert_eq!(engine.eval("(round 7/2)").unwrap(), SchemeValue::Int(4));
}

#[test]
fn proper_tail_call_optimization() {
    let mut engine = Engine::new();
    let res: i64 = engine
        .eval_as(
            r#"
            (define (even-tail? n)
              (if (= n 0) #t (odd-tail? (- n 1))))
            (define (odd-tail? n)
              (if (= n 0) #f (even-tail? (- n 1))))
            (if (even-tail? 200000) 1 0)
            "#,
        )
        .unwrap();
    assert_eq!(res, 1);
}

#[test]
fn continuations_dynamic_wind_and_delimited_shift_reset() {
    let mut engine = Engine::new();

    // Escaping call/cc + dynamic-wind
    let log = engine
        .eval(
            r#"
            (let ((events '()))
              (define (log! x) (set! events (cons x events)))
              (let ((val (call/cc
                           (lambda (exit)
                             (dynamic-wind
                               (lambda () (log! 'before))
                               (lambda () (log! 'body) (exit 42) (log! 'unreachable))
                               (lambda () (log! 'after)))))))
                (list val (reverse events))))
            "#,
        )
        .unwrap();
    assert_eq!(log.to_string(), "(42 (before body after))");

    // Delimited continuations (reset / shift)
    let delim: i64 = engine
        .eval_as(
            r#"
            (+ 1 (reset (+ 10 (shift k (+ (k 1) (k 2))))))
            "#,
        )
        .unwrap();
    assert_eq!(delim, 1 + (11 + 12));
}

#[test]
fn dynamic_parameters_and_guard_exceptions() {
    let mut engine = Engine::new();
    let res: Vec<i64> = engine
        .eval_as(
            r#"
            (define p (make-parameter 10 (lambda (x) (* x 2))))
            (define before (p))
            (define caught
              (guard (ex
                      ((equal? ex 'boom) (p)))
                (parameterize ((p 50))
                  (raise 'boom))))
            (list before caught (p))
            "#,
        )
        .unwrap();
    // Converter doubles initial 10 -> 20; guard unwinds parameterize so (p) is back to 20!
    assert_eq!(res, vec![20, 20, 20]);
}

#[test]
fn multiple_values_and_define_values() {
    let mut engine = Engine::new();
    let res: Vec<i64> = engine
        .eval_as(
            r#"
            (define-values (a b c) (values 10 20 30))
            (let*-values (((x y) (values (+ a 1) (+ b 2)))
                          ((z) (+ x y c)))
              (list a b c x y z))
            "#,
        )
        .unwrap();
    assert_eq!(res, vec![10, 20, 30, 11, 22, 63]);
}

#[test]
fn streaming_textual_and_binary_ports() {
    let mut engine = Engine::new();
    let out: String = engine
        .eval_as(
            r#"
            (let ((out (open-output-string)))
              (write-string "hello " out)
              (write-char #\λ out)
              (newline out)
              (write '(1 2 3) out)
              (get-output-string out))
            "#,
        )
        .unwrap();
    assert_eq!(out, "hello λ\n(1 2 3)");

    let read_res = engine
        .eval(
            r#"
            (let ((in (open-input-string "line1\n(a b 42)")))
              (let* ((l1 (read-line in))
                     (c (peek-char in))
                     (datum (read in))
                     (eof (read in)))
                (list l1 c datum (eof-object? eof))))
            "#,
        )
        .unwrap();
    assert_eq!(read_res.to_string(), "(\"line1\" #\\( (a b 42) #t)");

    let bin_res: Vec<i64> = engine
        .eval_as(
            r#"
            (let ((out (open-output-bytevector)))
              (write-u8 65 out)
              (write-bytevector #u8(66 67 68) out 1 3)
              (let ((in (open-input-bytevector (get-output-bytevector out))))
                (let* ((p (peek-u8 in))
                       (b1 (read-u8 in))
                       (rest (read-bytevector 10 in)))
                  (list p b1 (bytevector-length rest) (bytevector-u8-ref rest 0) (bytevector-u8-ref rest 1)))))
            "#,
        )
        .unwrap();
    assert_eq!(bin_res, vec![65, 65, 2, 67, 68]);
}

#[test]
fn equal_handles_long_and_cyclic_structures_and_eval_rejects_cycles() {
    let mut engine = Engine::new();

    // Long lists (well beyond the old 256-step recursion cap).
    let long_eq: Vec<bool> = engine
        .eval_as(
            r#"
            (define (make-seq n tail)
              (let loop ((k n) (acc tail))
                (if (= k 0) acc (loop (- k 1) (cons k acc)))))
            (list
              (equal? (make-seq 1000 '()) (make-seq 1000 '()))
              (equal? (make-seq 1000 '(1)) (make-seq 1000 '(2))))
            "#,
        )
        .unwrap();
    assert_eq!(long_eq, vec![true, false]);

    // R7RS 6.1 coinductive equality on cyclic lists and vectors.
    let cyclic_eq: Vec<bool> = engine
        .eval_as(
            r#"
            (define a (list 1 2))
            (set-cdr! (cdr a) a)
            (define b (list 1 2 1 2))
            (set-cdr! (cdr (cdr (cdr b))) b)
            (define c (list 1 3))
            (set-cdr! (cdr c) c)
            (define v1 (vector #f 10))
            (vector-set! v1 0 v1)
            (define v2 (vector #f 10))
            (vector-set! v2 0 v2)
            (define v3 (vector #f 99))
            (vector-set! v3 0 v3)
            (list (equal? a b) (equal? a c) (equal? v1 v2) (equal? v1 v3))
            "#,
        )
        .unwrap();
    assert_eq!(cyclic_eq, vec![true, false, true, false]);

    // Evaluating a cyclic datum returns a clean runtime error instead of looping forever.
    let err = engine
        .eval(
            r#"
            (let ((cyc (list '+ 1)))
              (set-cdr! (cdr cyc) cyc)
              (eval cyc))
            "#,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("cyclic"),
        "expected cyclic datum error, got: {err}"
    );

    // Shared (acyclic) DAG datums still evaluate cleanly.
    let shared: i64 = engine
        .eval_as(
            r#"
            (let ((sub (list '+ 1 2)))
              (eval (list '+ sub sub)))
            "#,
        )
        .unwrap();
    assert_eq!(shared, 6);
}

#[test]
fn string_to_number_r7rs_prefixes_and_special_reals() {
    let mut engine = Engine::new();

    // Radix prefixes (#b, #o, #d, #x) and exactness prefixes (#e, #i) in either order.
    let ints: Vec<i64> = engine
        .eval_as(
            r##"
            (list
              (string->number "#b1010")
              (string->number "#B-1010")
              (string->number "#o77")
              (string->number "#d42")
              (string->number "#xff")
              (string->number "#X-10")
              (string->number "#x10" 2)
              (string->number "#e#xff")
              (string->number "#x#e10"))
            "##,
        )
        .unwrap();
    assert_eq!(ints, vec![10, -10, 63, 42, 255, -16, 16, 255, 16]);

    // Exactness conversion (#e on decimal/scientific -> exact base-10 rational,
    // without binary IEEE-754 rounding drift; #i on rational/int -> float).
    assert_eq!(
        engine
            .eval(r##"(string->number "#e1.5")"##)
            .unwrap()
            .to_string(),
        "3/2"
    );
    assert_eq!(
        engine
            .eval(r##"(string->number "#e0.1")"##)
            .unwrap()
            .to_string(),
        "1/10"
    );
    assert_eq!(
        engine
            .eval(r##"(string->number "#e1e-3")"##)
            .unwrap()
            .to_string(),
        "1/1000"
    );
    assert_eq!(
        engine
            .eval(r##"(string->number "#e-2.50")"##)
            .unwrap()
            .to_string(),
        "-5/2"
    );
    assert_eq!(
        engine
            .eval(r##"(string->number "#e1e3")"##)
            .unwrap()
            .to_string(),
        "1000"
    );
    assert_eq!(
        engine
            .eval(r##"(string->number "#e1e-25")"##)
            .unwrap()
            .to_string(),
        "1/10000000000000000000000000"
    );
    assert_eq!(
        engine
            .eval(r##"(inexact? (string->number "#i3/4"))"##)
            .unwrap(),
        SchemeValue::Bool(true)
    );
    assert_eq!(
        engine
            .eval(r##"(string->number "#i#x10")"##)
            .unwrap()
            .to_string(),
        "16.0"
    );

    // R7RS special non-finite reals round-trip with number->string.
    let specials: Vec<bool> = engine
        .eval_as(
            r##"
            (list
              (infinite? (string->number "+inf.0"))
              (and (infinite? (string->number "-inf.0")) (< (string->number "-inf.0") 0))
              (nan? (string->number "+nan.0"))
              (nan? (string->number "-nan.0"))
              (not (string->number "#e+inf.0"))
              (not (string->number "inf"))
              (not (string->number "nan"))
              (not (string->number "#x#b10"))
              (not (string->number "#e#i1")))
            "##,
        )
        .unwrap();
    assert_eq!(specials, vec![true; 9]);
}

#[test]
fn write_read_round_trips_special_and_escaped_symbols() {
    let mut engine = Engine::new();

    // Every tricky symbol round-trips through write -> read.
    let round_trips: Vec<bool> = engine
        .eval_as(
            r##"
            (define (rt s)
              (let* ((sym (string->symbol s))
                     (out (open-output-string)))
                (write sym out)
                (let ((back (read (open-input-string (get-output-string out)))))
                  (and (symbol? back) (eq? sym back)))))
            (list
              (rt "")
              (rt ".")
              (rt "a b")
              (rt "a|b")
              (rt "a\\b")
              (rt "a\nb\tc")
              (rt (string #\a (integer->char 7) #\b))
              (rt "123")
              (rt "-3/4")
              (rt "+inf.0")
              (rt "(paren)")
              (rt "#hash")
              (rt "plain-symbol")
              (rt "café"))
            "##,
        )
        .unwrap();
    assert_eq!(round_trips, vec![true; 14]);

    // Normal symbols stay bare (no unnecessary vertical bars), display stays unquoted.
    let formatted: Vec<String> = engine
        .eval_as(
            r#"
            (define (wr v)
              (let ((out (open-output-string))) (write v out) (get-output-string out)))
            (define (dsp v)
              (let ((out (open-output-string))) (display v out) (get-output-string out)))
            (list
              (wr 'foo-bar?)
              (wr '+)
              (wr (string->symbol "a b"))
              (wr (string->symbol ""))
              (dsp (string->symbol "a b")))
            "#,
        )
        .unwrap();
    assert_eq!(formatted, vec!["foo-bar?", "+", "|a b|", "||", "a b"]);
}

#[test]
fn number_to_string_preserves_inexact_and_r7rs_special_reals() {
    let mut engine = Engine::new();

    let formatted: Vec<String> = engine
        .eval_as(
            r#"
            (list
              (number->string 1.0)
              (number->string -0.0)
              (number->string (/ 1.0 0.0))
              (number->string (/ -1.0 0.0))
              (number->string (/ 0.0 0.0)))
            "#,
        )
        .unwrap();
    assert_eq!(formatted, vec!["1.0", "-0.0", "+inf.0", "-inf.0", "+nan.0"]);

    let roundtrips: Vec<bool> = engine
        .eval_as(
            r#"
            (list
              (inexact? (string->number (number->string 1.0)))
              (infinite? (string->number (number->string (/ 1.0 0.0))))
              (and (infinite? (string->number (number->string (/ -1.0 0.0))))
                   (< (string->number (number->string (/ -1.0 0.0))) 0))
              (nan? (string->number (number->string (/ 0.0 0.0)))))
            "#,
        )
        .unwrap();
    assert_eq!(roundtrips, vec![true; 4]);

    // Non-decimal radix on an inexact float returns a runtime error (R7RS 6.2.7).
    assert!(engine.eval("(number->string 1.5 16)").is_err());
}

#[test]
fn cyclic_lists_terminate_cleanly_in_list_ops_json_and_ffi() {
    let mut engine = Engine::new();

    // Every list-consuming primitive must reject cyclic lists cleanly instead of OOMing.
    for expr in [
        "(let ((c (list 1 2))) (set-cdr! (cdr c) c) (json-stringify c))",
        "(let ((c (list 1 2))) (set-cdr! (cdr c) c) (length c))",
        "(let ((c (list 1 2))) (set-cdr! (cdr c) c) (reverse c))",
        "(let ((c (list 1 2))) (set-cdr! (cdr c) c) (append c '(3)))",
        "(let ((c (list 1 2))) (set-cdr! (cdr c) c) (apply + c))",
        "(let ((c (list 1 2))) (set-cdr! (cdr c) c) (list->vector c))",
    ] {
        let err = engine.eval(expr).unwrap_err();
        assert!(
            err.to_string().contains("cyclic"),
            "expected cyclic error for {expr}, got: {err}"
        );
    }

    // Passing a cyclic list across the Rust FFI Vec<T> boundary returns an error cleanly.
    let ffi_err: Result<Vec<i64>, _> =
        engine.eval_as("(let ((c (list 1 2))) (set-cdr! (cdr c) c) c)");
    assert!(ffi_err.is_err(), "expected FFI error on cyclic list");

    // member/memq/memv and assoc/assq/assv terminate on cyclic lists (found & missing).
    let search: Vec<bool> = engine
        .eval_as(
            r#"
            (let ((c (list 1 2 3))
                  (a (list '(x . 10) '(y . 20))))
              (set-cdr! (cddr c) (cdr c))
              (set-cdr! (cdr a) a)
              (list
                (pair? (member 3 c))
                (not (member 99 c))
                (not (memq 99 c))
                (not (memv 99 c))
                (equal? (assoc 'y a) '(y . 20))
                (not (assoc 'missing a))
                (not (assq 'missing a))
                (not (assv 'missing a))))
            "#,
        )
        .unwrap();
    assert_eq!(search, vec![true; 8]);
}
