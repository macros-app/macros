use std::sync::OnceLock;

use crate::bytecode::Compiler;
use crate::frontend::datum::Datum;
use crate::frontend::parser::Parser;
use crate::macros::MacroExpander;
use crate::runtime::VM;

const PRELUDE: &str = r#"
;; Control & exception wrappers (flat VM frames, fully continuation-safe)
(define (dynamic-wind before thunk after)
  (before)
  (%push-winder! before after)
  (let ((result (thunk)))
    (%pop-winder!)
    (after)
    result))

(define (with-exception-handler handler thunk)
  (%push-exception-handler! handler)
  (let ((result (thunk)))
    (%pop-exception-handler!)
    result))

(define (raise obj)
  (%raise-continuable obj)
  (error "non-continuable exception handler returned" obj))

(define (call-with-values producer consumer)
  (%apply-values consumer (producer)))

;; Pair accessors
(define (caar x) (car (car x)))
(define (cadr x) (car (cdr x)))
(define (cdar x) (cdr (car x)))
(define (cddr x) (cdr (cdr x)))
(define (caaar x) (car (car (car x))))
(define (caadr x) (car (car (cdr x))))
(define (cadar x) (car (cdr (car x))))
(define (caddr x) (car (cdr (cdr x))))
(define (cdaar x) (cdr (car (car x))))
(define (cdadr x) (cdr (car (cdr x))))
(define (cddar x) (cdr (cdr (car x))))
(define (cdddr x) (cdr (cdr (cdr x))))
(define (caaaar x) (car (car (car (car x)))))
(define (caaadr x) (car (car (car (cdr x)))))
(define (caadar x) (car (car (cdr (car x)))))
(define (caaddr x) (car (car (cdr (cdr x)))))
(define (cadaar x) (car (cdr (car (car x)))))
(define (cadadr x) (car (cdr (car (cdr x)))))
(define (caddar x) (car (cdr (cdr (car x)))))
(define (cadddr x) (car (cdr (cdr (cdr x)))))
(define (cdaaar x) (cdr (car (car (car x)))))
(define (cdaadr x) (cdr (car (car (cdr x)))))
(define (cdadar x) (cdr (car (cdr (car x)))))
(define (cdaddr x) (cdr (car (cdr (cdr x)))))
(define (cddaar x) (cdr (cdr (car (car x)))))
(define (cddadr x) (cdr (cdr (car (cdr x)))))
(define (cdddar x) (cdr (cdr (cdr (car x)))))
(define (cddddr x) (cdr (cdr (cdr (cdr x)))))

(define first car)
(define second cadr)
(define third caddr)
(define rest cdr)

;; Combinators
(define (identity x) x)
(define (constantly x) (lambda _ x))
(define (compose . fns)
  (if (null? fns)
      identity
      (let loop ((fs (reverse fns)))
        (if (null? (cdr fs))
            (car fs)
            (let ((f (car fs))
                  (g (loop (cdr fs))))
              (lambda args (g (apply f args))))))))

;; Higher-order list operations (tail-recursive)
(define (map f lst . more)
  (if (null? more)
      (let loop ((xs lst) (acc '()))
        (if (null? xs)
            (reverse acc)
            (loop (cdr xs) (cons (f (car xs)) acc))))
      (let loop ((lists (cons lst more)) (acc '()))
        (if (any null? lists)
            (reverse acc)
            (loop (map cdr lists) (cons (apply f (map car lists)) acc))))))

(define (for-each f lst . more)
  (if (null? more)
      (let loop ((xs lst))
        (unless (null? xs)
          (f (car xs))
          (loop (cdr xs))))
      (let loop ((lists (cons lst more)))
        (unless (any null? lists)
          (apply f (map car lists))
          (loop (map cdr lists))))))

(define (filter pred lst)
  (let loop ((xs lst) (acc '()))
    (cond
      ((null? xs) (reverse acc))
      ((pred (car xs)) (loop (cdr xs) (cons (car xs) acc)))
      (else (loop (cdr xs) acc)))))

(define (foldl f init lst)
  (let loop ((acc init) (xs lst))
    (if (null? xs)
        acc
        (loop (f (car xs) acc) (cdr xs)))))

(define (foldr f init lst)
  (if (null? lst)
      init
      (f (car lst) (foldr f init (cdr lst)))))

(define (any pred lst)
  (let loop ((xs lst))
    (cond
      ((null? xs) #f)
      ((pred (car xs)) => identity)
      (else (loop (cdr xs))))))

(define (every pred lst)
  (let loop ((xs lst))
    (cond
      ((null? xs) #t)
      ((not (pred (car xs))) #f)
      (else (loop (cdr xs))))))

(define (range start . rest)
  (let* ((end (if (null? rest) start (car rest)))
         (from (if (null? rest) 0 start))
         (step (if (and (not (null? rest)) (not (null? (cdr rest)))) (cadr rest) 1)))
    (let loop ((i from) (acc '()))
      (if (if (> step 0) (>= i end) (<= i end))
          (reverse acc)
          (loop (+ i step) (cons i acc))))))

(define (take lst n)
  (let loop ((xs lst) (k n) (acc '()))
    (if (or (<= k 0) (null? xs))
        (reverse acc)
        (loop (cdr xs) (- k 1) (cons (car xs) acc)))))

(define (drop lst n)
  (let loop ((xs lst) (k n))
    (if (or (<= k 0) (null? xs))
        xs
        (loop (cdr xs) (- k 1)))))

(define (remove-equal x lst)
  (filter (lambda (item) (not (equal? item x))) lst))

(define (flatten lst)
  (let loop ((xs lst) (acc '()))
    (cond
      ((null? xs) (reverse acc))
      ((pair? (car xs))
       (loop (cdr xs) (append (reverse (flatten (car xs))) acc)))
      ((null? (car xs))
       (loop (cdr xs) acc))
      (else
       (loop (cdr xs) (cons (car xs) acc))))))

;; Steel-inspired composable transducers
(struct %Reduced (value) #:transparent)
(define (reduced x) (%Reduced x))
(define (reduced? x) (%Reduced? x))
(define (unreduced x) (if (%Reduced? x) (%Reduced-value x) x))

(define (mapping f)
  (lambda (rf)
    (lambda (acc item)
      (rf acc (f item)))))

(define (filtering pred)
  (lambda (rf)
    (lambda (acc item)
      (if (pred item)
          (rf acc item)
          acc))))

(define (taking n)
  (lambda (rf)
    (let ((remaining n))
      (lambda (acc item)
        (if (<= remaining 0)
            (reduced acc)
            (begin
              (set! remaining (- remaining 1))
              (let ((next (rf acc item)))
                (if (<= remaining 0)
                    (if (reduced? next) next (reduced next))
                    next))))))))

(define (dropping n)
  (lambda (rf)
    (let ((to-drop n))
      (lambda (acc item)
        (if (> to-drop 0)
            (begin
              (set! to-drop (- to-drop 1))
              acc)
            (rf acc item))))))

(define (flat-mapping f)
  (lambda (rf)
    (lambda (acc item)
      (let loop ((a acc) (xs (f item)))
        (cond
          ((reduced? a) a)
          ((null? xs) a)
          (else (loop (rf a (car xs)) (cdr xs))))))))

(define (composing . xfs)
  (apply compose xfs))

(define (transduce coll xf reducer init)
  (let ((step (xf reducer)))
    (cond
      ((or (null? coll) (pair? coll))
       (let loop ((acc init) (xs coll))
         (cond
           ((reduced? acc) (unreduced acc))
           ((null? xs) acc)
           (else (loop (step acc (car xs)) (cdr xs))))))
      ((vector? coll)
       (let ((len (vector-length coll)))
         (let loop ((acc init) (i 0))
           (cond
             ((reduced? acc) (unreduced acc))
             ((>= i len) acc)
             (else (loop (step acc (vector-ref coll i)) (+ i 1)))))))
      (else
       (error "transduce: expected list or vector" coll)))))

(define (into-list coll xf)
  (reverse (transduce coll xf (lambda (acc x) (cons x acc)) '())))

(define (into-vector coll xf)
  (list->vector (into-list coll xf)))

(define (into-sum coll xf)
  (transduce coll xf + 0))

(define (into-count coll xf)
  (transduce coll xf (lambda (acc _) (+ acc 1)) 0))
"#;

static EXPANDED_PRELUDE: OnceLock<Vec<Datum>> = OnceLock::new();

fn expanded_prelude() -> &'static [Datum] {
    EXPANDED_PRELUDE.get_or_init(|| {
        let parsed =
            Parser::parse(PRELUDE, "<prelude>").expect("macros-scheme prelude parse failed");
        let mut expander = MacroExpander::new();
        expander
            .expand_all(&parsed)
            .expect("macros-scheme prelude macro expansion failed")
    })
}

pub fn install(vm: &mut VM) {
    let saved_limit = vm.sandbox.instruction_limit;
    vm.sandbox.instruction_limit = None;
    let res = (|| {
        let expanded = expanded_prelude();
        let proto = Compiler::compile_top_level(
            &mut vm.heap,
            &mut vm.interner,
            &mut vm.next_prototype_id,
            expanded,
            "<prelude>",
        )?;
        vm.prepare_top_level_frame(proto)?;
        vm.run_loop(0)
    })();
    vm.sandbox.instruction_limit = saved_limit;
    if let Err(err) = res {
        panic!("macros-scheme prelude initialization failed: {err}");
    }
}
