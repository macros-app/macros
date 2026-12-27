use macros_scheme::{Engine, SchemeValue};

#[test]
fn closures_mutation_and_assignment_conversion() {
    let mut engine = Engine::new();
    let res: i64 = engine
        .eval_as(
            r#"
            (define (make-counter start)
              (let ((n start))
                (lambda (step)
                  (set! n (+ n step))
                  n)))
            (define c (make-counter 10))
            (+ (c 1) (c 5) (c 4))
            "#,
        )
        .unwrap();
    assert_eq!(res, 11 + 16 + 20);
}

#[test]
fn hygienic_syntax_rules_macros() {
    let mut engine = Engine::new();
    // Classic hygiene test: macro-introduced `tmp` must not capture caller's `tmp`!
    let res: Vec<i64> = engine
        .eval_as(
            r#"
            (define-syntax swap!
              (syntax-rules ()
                ((_ a b)
                 (let ((tmp a))
                   (set! a b)
                   (set! b tmp)))))
            (let ((tmp 1) (other 2))
              (swap! tmp other)
              (list tmp other))
            "#,
        )
        .unwrap();
    assert_eq!(res, vec![2, 1]);

    // Ellipses, literals, and local let-syntax
    let res2: i64 = engine
        .eval_as(
            r#"
            (define-syntax my-cond
              (syntax-rules (else =>)
                ((_ (else result ...)) (begin result ...))
                ((_ (test => fn) rest ...)
                 (let ((v test))
                   (if v (fn v) (my-cond rest ...))))
                ((_ (test result ...) rest ...)
                 (if test (begin result ...) (my-cond rest ...)))))
            (my-cond
              ((assoc 'b '((a . 1) (b . 42))) => cdr)
              (else 0))
            "#,
        )
        .unwrap();
    assert_eq!(res2, 42);
}

#[test]
fn derived_forms_quasiquote_do_case_delay() {
    let mut engine = Engine::new();

    // Quasiquote + unquote + unquote-splicing + vectors
    let qq = engine
        .eval(
            r#"
            (let ((x 2) (xs '(3 4)))
              `(1 ,x ,@xs 5))
            "#,
        )
        .unwrap();
    assert_eq!(qq.to_string(), "(1 2 3 4 5)");

    // `do` loop
    let sum: i64 = engine
        .eval_as(
            r#"
            (do ((i 1 (+ i 1))
                 (acc 0 (+ acc i)))
                ((> i 10) acc))
            "#,
        )
        .unwrap();
    assert_eq!(sum, 55);

    // `case` with `=>`
    let c: String = engine
        .eval_as(
            r#"
            (case (+ 1 2)
              ((1 2) "low")
              ((3 4) => (lambda (x) (string-append "got-" (number->string x))))
              (else "other"))
            "#,
        )
        .unwrap();
    assert_eq!(c, "got-3");

    // `delay` / `force` memoization
    let forced: Vec<i64> = engine
        .eval_as(
            r#"
            (let ((calls 0))
              (let ((p (delay (begin (set! calls (+ calls 1)) (* 6 7)))))
                (list (force p) (force p) calls)))
            "#,
        )
        .unwrap();
    assert_eq!(forced, vec![42, 42, 1]);
}

#[test]
fn structs_records_and_pattern_matching() {
    let mut engine = Engine::new();
    let out: Vec<i64> = engine
        .eval_as(
            r#"
            (struct Point (x y) #:transparent #:mutable)
            (define p (Point 3 4))
            (set-Point-x! p 10)

            (define-record-type <box2>
              (make-box2 a b)
              box2?
              (a box2-a)
              (b box2-b set-box2-b!))
            (define b (make-box2 1 2))
            (set-box2-b! b 99)

            (define (classify v)
              (match v
                ((Point x y) #:when (> x 5) (+ x y))
                ((list a b c) (* a b c))
                ((cons h t) (+ h (length t)))
                ((vector x y) (- x y))
                ((? number? n) (* n 2))
                (_ -1)))

            (list (classify p)
                  (classify '(2 3 4))
                  (classify '(100 1 2 3))
                  (classify #(50 8))
                  (classify 7)
                  (box2-b b))
            "#,
        )
        .unwrap();
    assert_eq!(out, vec![14, 24, 103, 42, 14, 99]);
}

#[test]
fn composable_transducers() {
    let mut engine = Engine::new();
    let sum: i64 = engine
        .eval_as(
            r#"
            (into-sum (range 1 100)
                      (composing (filtering even?)
                                 (mapping (λ (x) (* x x)))
                                 (taking 5)))
            "#,
        )
        .unwrap();
    assert_eq!(sum, 220);

    let items: Vec<i64> = engine
        .eval_as(
            r#"
            (into-list #(1 2 3 4 5)
                       (composing (dropping 1)
                                  (flat-mapping (lambda (x) (list x (* x 10))))
                                  (taking 4)))
            "#,
        )
        .unwrap();
    assert_eq!(items, vec![2, 20, 3, 30]);
}

#[test]
fn virtual_modules_only_in_prefix_in_and_define_library() {
    let mut engine = Engine::new();
    engine.register_module(
        "math/vec",
        r#"
        (provide vec-add vec-scale)
        (define secret 99)
        (define (vec-add a b) (list (+ (car a) (car b)) (+ (cadr a) (cadr b))))
        (define (vec-scale k v) (list (* k (car v)) (* k (cadr v))))
        "#,
    );

    let res: Vec<i64> = engine
        .eval_as(
            r#"
            (require (prefix-in "math/vec" v:))
            (v:vec-scale 3 (v:vec-add '(1 2) '(4 5)))
            "#,
        )
        .unwrap();
    assert_eq!(res, vec![15, 21]);

    // `secret` was not provided so must remain lexically private
    assert!(engine.eval("secret").is_err());

    // R7RS define-library + only-in
    let lib_res: i64 = engine
        .eval_as(
            r#"
            (define-library (demo counter)
              (export bump)
              (begin
                (define state 0)
                (define (bump n)
                  (set! state (+ state n))
                  state)))
            (require (only-in (demo counter) bump))
            (+ (bump 10) (bump 5))
            "#,
        )
        .unwrap();
    assert_eq!(lib_res, 25);

    // Hash map operations
    let hm_val = engine
        .eval(
            r#"
            (let* ((h (hash "a" 1 "b" 2))
                   (h2 (hash-insert h "c" 3)))
              (list (hash-ref h2 "c")
                    (hash-contains? h "c")
                    (hash-length h2)))
            "#,
        )
        .unwrap();
    assert_eq!(
        hm_val,
        SchemeValue::List(vec![
            SchemeValue::Int(3),
            SchemeValue::Bool(false),
            SchemeValue::Int(3),
        ])
    );
}
