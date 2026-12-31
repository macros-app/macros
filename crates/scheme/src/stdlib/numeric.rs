use std::cmp::Ordering;

use crate::frontend::SchemeError;
use crate::runtime::VM;
use crate::value::heap_objects::{ControlPrimitiveKind, HeapObject, NativeArity};
use crate::value::{BigInt, Rational, Value};

pub fn install(vm: &mut VM) {
    vm.register_native(
        "+",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.is_empty() {
                return Ok(Value::from_fixnum_unchecked(0));
            }
            if args.len() == 1 {
                if !args[0].is_number() {
                    return Err(SchemeError::type_err(
                        "number",
                        vm.type_name(args[0]),
                        Some("+"),
                        vm.current_span(),
                    ));
                }
                return Ok(args[0]);
            }
            let mut acc = args[0];
            for &arg in &args[1..] {
                acc = vm.numeric_add(acc, arg)?;
            }
            Ok(acc)
        },
    );

    vm.register_native(
        "-",
        NativeArity::AtLeast(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.len() == 1 {
                return vm.numeric_sub(Value::from_fixnum_unchecked(0), args[0]);
            }
            let mut acc = args[0];
            for &arg in &args[1..] {
                acc = vm.numeric_sub(acc, arg)?;
            }
            Ok(acc)
        },
    );

    vm.register_native(
        "*",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.is_empty() {
                return Ok(Value::from_fixnum_unchecked(1));
            }
            if args.len() == 1 {
                if !args[0].is_number() {
                    return Err(SchemeError::type_err(
                        "number",
                        vm.type_name(args[0]),
                        Some("*"),
                        vm.current_span(),
                    ));
                }
                return Ok(args[0]);
            }
            let mut acc = args[0];
            for &arg in &args[1..] {
                acc = vm.numeric_mul(acc, arg)?;
            }
            Ok(acc)
        },
    );

    vm.register_native(
        "/",
        NativeArity::AtLeast(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.len() == 1 {
                return vm.numeric_div(Value::from_fixnum_unchecked(1), args[0]);
            }
            let mut acc = args[0];
            for &arg in &args[1..] {
                acc = vm.numeric_div(acc, arg)?;
            }
            Ok(acc)
        },
    );

    vm.register_native(
        "=",
        NativeArity::AtLeast(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            for w in args.windows(2) {
                if !vm.numeric_equal(w[0], w[1])? {
                    return Ok(Value::FALSE);
                }
            }
            Ok(Value::TRUE)
        },
    );

    type OrdPred = fn(Ordering) -> bool;
    let cmp_ops: &[(&str, OrdPred)] = &[
        ("<", |o| o == Ordering::Less),
        ("<=", |o| matches!(o, Ordering::Less | Ordering::Equal)),
        (">", |o| o == Ordering::Greater),
        (">=", |o| matches!(o, Ordering::Greater | Ordering::Equal)),
    ];
    for &(name, pred) in cmp_ops {
        vm.register_native(
            name,
            NativeArity::AtLeast(2),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                for w in args.windows(2) {
                    match vm.numeric_compare(w[0], w[1])? {
                        Some(ord) if pred(ord) => {}
                        _ => return Ok(Value::FALSE),
                    }
                }
                Ok(Value::TRUE)
            },
        );
    }

    vm.register_native(
        "quotient",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = vm.expect_bigint(args[0], "quotient")?;
            let b = vm.expect_bigint(args[1], "quotient")?;
            if b.is_zero() {
                return Err(vm.runtime_error("Division by zero in quotient"));
            }
            let q = &a / &b;
            vm.alloc_with_gc(|h| h.make_bigint(q.clone()))
        },
    );

    vm.register_native(
        "remainder",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = vm.expect_bigint(args[0], "remainder")?;
            let b = vm.expect_bigint(args[1], "remainder")?;
            if b.is_zero() {
                return Err(vm.runtime_error("Division by zero in remainder"));
            }
            let r = &a % &b;
            vm.alloc_with_gc(|h| h.make_bigint(r.clone()))
        },
    );

    vm.register_native(
        "modulo",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = vm.expect_bigint(args[0], "modulo")?;
            let b = vm.expect_bigint(args[1], "modulo")?;
            if b.is_zero() {
                return Err(vm.runtime_error("Division by zero in modulo"));
            }
            let mut r = &a % &b;
            if !r.is_zero() && r.is_negative() != b.is_negative() {
                r = &r + &b;
            }
            vm.alloc_with_gc(|h| h.make_bigint(r.clone()))
        },
    );

    vm.register_native(
        "truncate/",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = vm.expect_bigint(args[0], "truncate/")?;
            let b = vm.expect_bigint(args[1], "truncate/")?;
            if b.is_zero() {
                return Err(vm.runtime_error("Division by zero in truncate/"));
            }
            let (q, r) = a.quotient_and_remainder(&b);
            vm.heap.disable_gc();
            let res = (|| {
                let qv = vm.heap.make_bigint(q)?;
                let rv = vm.heap.make_bigint(r)?;
                vm.heap.allocate(HeapObject::MultiValues(vec![qv, rv]))
            })();
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "floor/",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = vm.expect_bigint(args[0], "floor/")?;
            let b = vm.expect_bigint(args[1], "floor/")?;
            if b.is_zero() {
                return Err(vm.runtime_error("Division by zero in floor/"));
            }
            let (mut q, mut r) = a.quotient_and_remainder(&b);
            if !r.is_zero() && r.is_negative() != b.is_negative() {
                q = &q - &BigInt::one();
                r = &r + &b;
            }
            vm.heap.disable_gc();
            let res = (|| {
                let qv = vm.heap.make_bigint(q)?;
                let rv = vm.heap.make_bigint(r)?;
                vm.heap.allocate(HeapObject::MultiValues(vec![qv, rv]))
            })();
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "rational?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| {
            if args[0].is_exact() {
                return Ok(Value::TRUE);
            }
            if let Some(f) = args[0].as_float() {
                return Ok(Value::from_bool(f.is_finite()));
            }
            Ok(Value::FALSE)
        },
    );

    vm.register_native(
        "exact-integer?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_exact_integer())),
    );

    vm.register_native(
        "numerator",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(r) = vm.heap.as_rational(args[0]).cloned() {
                return vm.alloc_with_gc(|h| h.make_bigint(r.numerator.clone()));
            }
            if let Some(b) = vm.heap.bigint_value(args[0]) {
                return vm.alloc_with_gc(|h| h.make_bigint(b.clone()));
            }
            if let Some(f) = args[0].as_float()
                && f.is_finite()
                && let Some((n, d)) = BigInt::exact_fraction(f)
            {
                let r = Rational::new(n, d);
                return Ok(Value::from_float(r.numerator.to_f64()));
            }
            Err(SchemeError::type_err(
                "rational",
                vm.type_name(args[0]),
                Some("numerator"),
                vm.current_span(),
            ))
        },
    );

    vm.register_native(
        "denominator",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(r) = vm.heap.as_rational(args[0]).cloned() {
                return vm.alloc_with_gc(|h| h.make_bigint(r.denominator.clone()));
            }
            if args[0].is_exact_integer() {
                return Ok(Value::from_fixnum_unchecked(1));
            }
            if let Some(f) = args[0].as_float()
                && f.is_finite()
                && let Some((n, d)) = BigInt::exact_fraction(f)
            {
                let r = Rational::new(n, d);
                return Ok(Value::from_float(r.denominator.to_f64()));
            }
            Err(SchemeError::type_err(
                "rational",
                vm.type_name(args[0]),
                Some("denominator"),
                vm.current_span(),
            ))
        },
    );

    vm.register_native(
        "gcd",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.is_empty() {
                return Ok(Value::from_fixnum_unchecked(0));
            }
            let mut acc = vm.expect_bigint(args[0], "gcd")?.magnitude();
            for &a in &args[1..] {
                acc = BigInt::gcd(&acc, &vm.expect_bigint(a, "gcd")?);
            }
            vm.alloc_with_gc(|h| h.make_bigint(acc.clone()))
        },
    );

    vm.register_native(
        "lcm",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.is_empty() {
                return Ok(Value::from_fixnum_unchecked(1));
            }
            let mut acc = vm.expect_bigint(args[0], "lcm")?.magnitude();
            for &a in &args[1..] {
                let next = vm.expect_bigint(a, "lcm")?.magnitude();
                if acc.is_zero() || next.is_zero() {
                    acc = BigInt::zero();
                    continue;
                }
                let g = BigInt::gcd(&acc, &next);
                let q = &acc / &g;
                if q.bit_length().saturating_add(next.bit_length()) > BigInt::MAX_EXACT_BITS {
                    return Err(vm.runtime_error(format!(
                        "lcm: exact integer result exceeds maximum supported bit length ({} bits)",
                        BigInt::MAX_EXACT_BITS
                    )));
                }
                acc = &q * &next;
            }
            vm.alloc_with_gc(|h| h.make_bigint(acc.clone()))
        },
    );

    vm.register_native(
        "exact-integer-sqrt",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let n = vm.expect_bigint(args[0], "exact-integer-sqrt")?;
            if n.is_negative() {
                return Err(vm.runtime_error("exact-integer-sqrt: argument must be non-negative"));
            }
            let (root, rem) = n.exact_integer_sqrt();
            vm.heap.disable_gc();
            let res = (|| {
                let rv = vm.heap.make_bigint(root)?;
                let mv = vm.heap.make_bigint(rem)?;
                vm.heap.allocate(HeapObject::MultiValues(vec![rv, mv]))
            })();
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "abs",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(b) = vm.heap.bigint_value(args[0]) {
                let mag = b.magnitude();
                return vm.alloc_with_gc(|h| h.make_bigint(mag.clone()));
            }
            if let Some(r) = vm.heap.as_rational(args[0]).cloned() {
                let mag = r.magnitude();
                return vm.alloc_with_gc(|h| h.make_rational(mag.clone()));
            }
            Ok(Value::from_float(vm.expect_double(args[0], "abs")?.abs()))
        },
    );

    for &(name, want_less) in &[("min", true), ("max", false)] {
        vm.register_native(
            name,
            NativeArity::AtLeast(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let mut best = args[0];
                let mut has_float = best.is_float();
                for &arg in &args[1..] {
                    if arg.is_float() {
                        has_float = true;
                    }
                    if let Some(ord) = vm.numeric_compare(arg, best)? {
                        if (want_less && ord == Ordering::Less)
                            || (!want_less && ord == Ordering::Greater)
                        {
                            best = arg;
                        }
                    } else {
                        return Ok(Value::from_float(f64::NAN));
                    }
                }
                if has_float && let Some(d) = vm.heap.double_value(best) {
                    return Ok(Value::from_float(d));
                }
                Ok(best)
            },
        );
    }

    vm.register_native(
        "zero?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.numeric_equal(args[0], Value::from_fixnum_unchecked(0))?,
            ))
        },
    );
    vm.register_native(
        "positive?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.numeric_gt(args[0], Value::from_fixnum_unchecked(0))?,
            ))
        },
    );
    vm.register_native(
        "negative?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.numeric_lt(args[0], Value::from_fixnum_unchecked(0))?,
            ))
        },
    );
    vm.register_native(
        "even?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.expect_bigint(args[0], "even?")?.is_even(),
            ))
        },
    );
    vm.register_native(
        "odd?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.expect_bigint(args[0], "odd?")?.is_odd(),
            ))
        },
    );
    vm.register_native(
        "finite?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args[0].is_exact() {
                return Ok(Value::TRUE);
            }
            Ok(Value::from_bool(
                vm.expect_double(args[0], "finite?")?.is_finite(),
            ))
        },
    );
    vm.register_native(
        "infinite?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args[0].is_exact() {
                return Ok(Value::FALSE);
            }
            Ok(Value::from_bool(
                vm.expect_double(args[0], "infinite?")?.is_infinite(),
            ))
        },
    );
    vm.register_native(
        "nan?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args[0].is_exact() {
                return Ok(Value::FALSE);
            }
            Ok(Value::from_bool(
                vm.expect_double(args[0], "nan?")?.is_nan(),
            ))
        },
    );

    for &name in &["exact->inexact", "inexact"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| Ok(Value::from_float(vm.expect_double(args[0], name)?)),
        );
    }
    for &name in &["inexact->exact", "exact"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                if args[0].is_exact() {
                    return Ok(args[0]);
                }
                if let Some(d) = args[0].as_float()
                    && d.is_finite()
                    && let Some((num, den)) = BigInt::exact_fraction(d)
                {
                    return vm.alloc_with_gc(|h| h.make_rational_parts(num.clone(), den.clone()));
                }
                Err(SchemeError::type_err(
                    "finite number",
                    vm.type_name(args[0]),
                    Some(name),
                    vm.current_span(),
                ))
            },
        );
    }

    type UnaryMathFn = fn(f64) -> f64;
    let unary_math: &[(&str, UnaryMathFn)] = &[
        ("sqrt", f64::sqrt),
        ("exp", f64::exp),
        ("log", f64::ln),
        ("sin", f64::sin),
        ("cos", f64::cos),
        ("tan", f64::tan),
        ("asin", f64::asin),
        ("acos", f64::acos),
        ("atan", f64::atan),
    ];
    for &(name, f) in unary_math {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| Ok(Value::from_float(f(vm.expect_double(args[0], name)?))),
        );
    }

    type RatRoundFn = fn(&Rational) -> BigInt;
    let rounding: &[(&str, RatRoundFn, UnaryMathFn)] = &[
        ("floor", Rational::floor_int, f64::floor),
        ("ceiling", Rational::ceiling_int, f64::ceil),
        ("truncate", Rational::truncate_int, f64::trunc),
        ("round", Rational::round_int, f64::round_ties_even),
    ];
    for &(name, rat_op, float_op) in rounding {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                if args[0].is_exact_integer() {
                    return Ok(args[0]);
                }
                if let Some(r) = vm.heap.as_rational(args[0]).cloned() {
                    let res = rat_op(&r);
                    return vm.alloc_with_gc(|h| h.make_bigint(res.clone()));
                }
                Ok(Value::from_float(float_op(
                    vm.expect_double(args[0], name)?,
                )))
            },
        );
    }

    vm.register_native(
        "expt",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args[0].is_exact() && args[1].is_exact_integer() {
                let base = vm.expect_rational(args[0], "expt")?;
                let exp = vm.expect_bigint(args[1], "expt")?;
                if exp.is_zero() {
                    return Ok(Value::from_fixnum_unchecked(1));
                }
                if base.is_zero() {
                    if exp.is_negative() {
                        return Err(vm.runtime_error("Division by zero in expt"));
                    }
                    return Ok(Value::from_fixnum_unchecked(0));
                }
                if base.is_integer() && base.numerator.is_one() {
                    return Ok(Value::from_fixnum_unchecked(1));
                }
                if base.is_integer() && base.numerator.is_neg_one() {
                    return Ok(Value::from_fixnum_unchecked(if exp.is_even() {
                        1
                    } else {
                        -1
                    }));
                }

                let abs_exp = exp
                    .to_i64()
                    .and_then(|e| usize::try_from(e.unsigned_abs()).ok())
                    .filter(|&e| e <= BigInt::MAX_EXACT_BITS)
                    .ok_or_else(|| {
                        vm.runtime_error(format!(
                            "expt: exact result exceeds maximum supported bit length ({} bits)",
                            BigInt::MAX_EXACT_BITS
                        ))
                    })?;

                // Bound worst-case numerator and denominator bit-lengths BEFORE calling
                // `BigInt::power` so schoolbook O(n^2) multiplication cannot hang or bypass
                // the sandbox heap memory limit.
                let num_bits = if base.numerator.magnitude_le_one() {
                    1
                } else {
                    abs_exp.saturating_mul(base.numerator.bit_length())
                };
                let den_bits = if base.denominator.is_one() {
                    1
                } else {
                    abs_exp.saturating_mul(base.denominator.bit_length())
                };
                if num_bits > BigInt::MAX_EXACT_BITS || den_bits > BigInt::MAX_EXACT_BITS {
                    return Err(vm.runtime_error(format!(
                        "expt: exact result exceeds maximum supported bit length ({} bits)",
                        BigInt::MAX_EXACT_BITS
                    )));
                }

                let est_bytes = num_bits
                    .div_ceil(8)
                    .saturating_add(den_bits.div_ceil(8))
                    .saturating_add(128);
                vm.reserve_memory_budget(est_bytes, args)?;

                // `base` is already canonical (gcd(|num|, den) == 1), so `num^k` and `den^k`
                // are guaranteed coprime — avoid an expensive redundant Euclidean `gcd`.
                let num_pow = base.numerator.power(abs_exp);
                let den_pow = base.denominator.power(abs_exp);
                let rat = if exp.is_negative() {
                    Rational::from_reduced(den_pow, num_pow)
                } else {
                    Rational::from_reduced(num_pow, den_pow)
                };
                return vm.alloc_with_gc(|h| h.make_rational(rat.clone()));
            }
            let a = vm.expect_double(args[0], "expt")?;
            let b = vm.expect_double(args[1], "expt")?;
            Ok(Value::from_float(a.powf(b)))
        },
    );

    vm.register_native(
        "number->string",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let radix = if args.len() == 2 {
                vm.expect_int(args[1], "number->string")? as u32
            } else {
                10
            };
            if !(2..=36).contains(&radix) {
                return Err(vm.runtime_error("number->string: radix must be between 2 and 36"));
            }
            let s = if let Some(b) = vm.heap.bigint_value(args[0]) {
                b.to_string_radix(radix)
            } else if let Some(r) = vm.heap.as_rational(args[0]) {
                format!(
                    "{}/{}",
                    r.numerator.to_string_radix(radix),
                    r.denominator.to_string_radix(radix)
                )
            } else if let Some(f) = args[0].as_float() {
                if radix != 10 {
                    return Err(vm.runtime_error(
                        "number->string: non-decimal radix is only supported for exact numbers",
                    ));
                }
                if f.is_nan() {
                    "+nan.0".to_string()
                } else if f.is_infinite() {
                    if f.is_sign_positive() {
                        "+inf.0"
                    } else {
                        "-inf.0"
                    }
                    .to_string()
                } else {
                    let s = f.to_string();
                    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                        format!("{s}.0")
                    } else {
                        s
                    }
                }
            } else {
                return Err(SchemeError::type_err(
                    "number",
                    vm.type_name(args[0]),
                    Some("number->string"),
                    vm.current_span(),
                ));
            };
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );

    vm.register_native(
        "string->number",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let raw = vm.expect_string(args[0], "string->number")?;
            let default_radix = if args.len() == 2 {
                vm.expect_int(args[1], "string->number")? as u32
            } else {
                10
            };
            if !(2..=36).contains(&default_radix) {
                return Ok(Value::FALSE);
            }

            // R7RS 6.2.7: optional `#b`/`#o`/`#d`/`#x` radix prefix and `#e`/`#i`
            // exactness prefix in either order (at most one of each).
            let mut s = raw.trim();
            let mut prefix_radix: Option<u32> = None;
            let mut exactness: Option<bool> = None; // Some(true) = #e, Some(false) = #i
            while let Some(rest) = s.strip_prefix('#') {
                let mut chars = rest.chars();
                let Some(flag) = chars.next() else {
                    return Ok(Value::FALSE);
                };
                match flag.to_ascii_lowercase() {
                    'b' if prefix_radix.is_none() => prefix_radix = Some(2),
                    'o' if prefix_radix.is_none() => prefix_radix = Some(8),
                    'd' if prefix_radix.is_none() => prefix_radix = Some(10),
                    'x' if prefix_radix.is_none() => prefix_radix = Some(16),
                    'e' if exactness.is_none() => exactness = Some(true),
                    'i' if exactness.is_none() => exactness = Some(false),
                    _ => return Ok(Value::FALSE),
                }
                s = chars.as_str();
            }

            let radix = prefix_radix.unwrap_or(default_radix);
            if s.is_empty() {
                return Ok(Value::FALSE);
            }

            // R7RS special non-finite reals (base 10 only; have no exact form).
            if radix == 10 {
                let special = match s.to_ascii_lowercase().as_str() {
                    "+inf.0" => Some(f64::INFINITY),
                    "-inf.0" => Some(f64::NEG_INFINITY),
                    "+nan.0" | "-nan.0" => Some(f64::NAN),
                    _ => None,
                };
                if let Some(f) = special {
                    return Ok(if exactness == Some(true) {
                        Value::FALSE
                    } else {
                        Value::from_float(f)
                    });
                }
            }

            let finish_exact = |vm: &mut VM, exact_val: Value| -> Result<Value, SchemeError> {
                if exactness == Some(false) {
                    Ok(Value::from_float(
                        vm.expect_double(exact_val, "string->number")?,
                    ))
                } else {
                    Ok(exact_val)
                }
            };

            if let Ok(i) = i64::from_str_radix(s, radix) {
                let val = vm.alloc_with_gc(|h| h.make_int(i))?;
                return finish_exact(vm, val);
            }
            if radix_digits_within_limit(s, radix)
                && let Some(big) = BigInt::from_str_radix(s, radix)
                && big.bit_length() <= BigInt::MAX_EXACT_BITS
            {
                let val = vm.alloc_with_gc(|h| h.make_bigint(big.clone()))?;
                return finish_exact(vm, val);
            }
            if let Some((n_str, d_str)) = s.split_once('/')
                && !d_str.is_empty()
                && !d_str.starts_with('+')
                && !d_str.starts_with('-')
                && radix_digits_within_limit(n_str, radix)
                && radix_digits_within_limit(d_str, radix)
                && let (Some(n), Some(d)) = (
                    BigInt::from_str_radix(n_str, radix),
                    BigInt::from_str_radix(d_str, radix),
                )
                && !d.is_zero()
                && n.bit_length() <= BigInt::MAX_EXACT_BITS
                && d.bit_length() <= BigInt::MAX_EXACT_BITS
            {
                let val = vm.alloc_with_gc(|h| h.make_rational_parts(n.clone(), d.clone()))?;
                return finish_exact(vm, val);
            }
            if radix == 10
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
                && (exactness == Some(false) || s.contains(['.', 'e', 'E']))
            {
                if exactness == Some(true) {
                    if let Some((num, den)) = parse_exact_decimal(s) {
                        return vm
                            .alloc_with_gc(|h| h.make_rational_parts(num.clone(), den.clone()));
                    }
                    return Ok(Value::FALSE);
                }
                if let Ok(d) = s.parse::<f64>() {
                    return Ok(Value::from_float(d));
                }
            }
            Ok(Value::FALSE)
        },
    );
}

/// Parse an exact base-10 decimal literal (`[+-]?(digits(.digits)?|.digits)([eE][+-]?digits)?`)
/// directly into an exact `(numerator, denominator)` pair without going through IEEE-754 `f64`,
/// so `#e0.1` yields `1/10` and `#e1e-3` yields `1/1000` (R7RS 6.2.7).
fn parse_exact_decimal(s: &str) -> Option<(BigInt, BigInt)> {
    const MAX_EXP: i32 = 10_000;
    let (negative, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(idx) => {
            let exp_str = &rest[idx + 1..];
            if exp_str.is_empty() {
                return None;
            }
            let exp_digits = exp_str
                .strip_prefix('+')
                .or_else(|| exp_str.strip_prefix('-'))
                .unwrap_or(exp_str);
            if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let exp: i32 = exp_str.parse().ok()?;
            if exp.abs() > MAX_EXP {
                return None;
            }
            (&rest[..idx], exp)
        }
        None => (rest, 0),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((i, f)) => {
            if f.contains('.') {
                return None;
            }
            (i, f)
        }
        None => (mantissa, ""),
    };
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let frac_len = i32::try_from(frac_part.len()).ok()?;
    let shift = exp.checked_sub(frac_len)?;
    if shift.abs() > MAX_EXP {
        return None;
    }
    let mut digits = String::with_capacity(1 + int_part.len() + frac_part.len());
    if negative {
        digits.push('-');
    }
    digits.push_str(int_part);
    digits.push_str(frac_part);
    if !radix_digits_within_limit(&digits, 10) {
        return None;
    }
    let value = BigInt::from_str_radix(&digits, 10)?;
    if value.is_zero() {
        return Some((BigInt::zero(), BigInt::one()));
    }
    if value
        .bit_length()
        .saturating_add(shift.unsigned_abs() as usize * 4)
        > BigInt::MAX_EXACT_BITS
    {
        return None;
    }
    if shift >= 0 {
        let scale = BigInt::from_i64(10).power(shift as usize);
        Some((&value * &scale, BigInt::one()))
    } else {
        let scale = BigInt::from_i64(10).power((-shift) as usize);
        Some((value, scale))
    }
}

/// Fast pre-check so `string->number` cannot spend O(n^2) time in `BigInt::from_str_radix`
/// on an adversarial multi-megabyte digit string before hitting `BigInt::MAX_EXACT_BITS`.
fn radix_digits_within_limit(s: &str, radix: u32) -> bool {
    let unsigned = s
        .strip_prefix('+')
        .or_else(|| s.strip_prefix('-'))
        .unwrap_or(s);
    let sig = unsigned.trim_start_matches('0');
    if sig.is_empty() {
        return true;
    }
    // Lower bound on bits per digit: floor(log2(radix)) >= 1 for radix >= 2.
    let min_bits_per_digit = (31 - radix.leading_zeros()) as usize;
    sig.len().saturating_mul(min_bits_per_digit) <= BigInt::MAX_EXACT_BITS + 64
}
