use crate::frontend::SchemeError;
use crate::runtime::VM;
use crate::value::Value;
use crate::value::heap_objects::{ControlPrimitiveKind, NativeArity};

pub fn install(vm: &mut VM) {
    install_strings(vm);
    install_characters(vm);
}

fn install_strings(vm: &mut VM) {
    vm.register_native(
        "string-length",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "string-length")?;
            let len = if s.is_ascii() {
                s.len()
            } else {
                s.chars().count()
            } as i64;
            if let Some(fix) = Value::from_fixnum(len) {
                return Ok(fix);
            }
            vm.alloc_with_gc(|h| h.make_int(len))
        },
    );
    vm.register_native(
        "string-ref",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "string-ref")?;
            let k = vm.expect_int(args[1], "string-ref")?;
            if k < 0 {
                return Err(vm.runtime_error(format!("string-ref: index {k} out of range")));
            }
            let ch = if s.is_ascii() {
                s.as_bytes().get(k as usize).map(|&b| b as char)
            } else {
                s.chars().nth(k as usize)
            };
            ch.map(Value::from_char)
                .ok_or_else(|| vm.runtime_error(format!("string-ref: index {k} out of range")))
        },
    );
    vm.register_native(
        "string-append",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut total_bytes = 0usize;
            for &arg in args {
                total_bytes =
                    total_bytes.saturating_add(vm.expect_str(arg, "string-append")?.len());
            }
            vm.reserve_memory_budget(32usize.saturating_add(total_bytes), args)?;
            let mut out = String::new();
            out.try_reserve_exact(total_bytes).map_err(|_| {
                vm.runtime_error(format!(
                    "string-append: cannot allocate string of {total_bytes} bytes"
                ))
            })?;
            for &arg in args {
                out.push_str(vm.expect_str(arg, "string-append")?);
            }
            vm.alloc_string(out)
        },
    );
    vm.register_native(
        "substring",
        NativeArity::Range(2, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "substring")?;
            let start = vm.expect_int(args[1], "substring")?;
            let sub = if s.is_ascii() {
                let len = s.len();
                let end = if args.len() == 3 {
                    vm.expect_int(args[2], "substring")?
                } else {
                    len as i64
                };
                if start < 0 || end < start || (end as usize) > len {
                    return Err(
                        vm.runtime_error(format!("substring: invalid range {start}..{end}"))
                    );
                }
                s[start as usize..end as usize].to_string()
            } else {
                let char_len = s.chars().count();
                let end = if args.len() == 3 {
                    vm.expect_int(args[2], "substring")?
                } else {
                    char_len as i64
                };
                if start < 0 || end < start || (end as usize) > char_len {
                    return Err(
                        vm.runtime_error(format!("substring: invalid range {start}..{end}"))
                    );
                }
                let start_u = start as usize;
                let end_u = end as usize;
                let start_byte = if start_u == char_len {
                    s.len()
                } else {
                    s.char_indices()
                        .nth(start_u)
                        .map(|(b, _)| b)
                        .unwrap_or(s.len())
                };
                let end_byte = if end_u == char_len {
                    s.len()
                } else {
                    s.char_indices()
                        .nth(end_u)
                        .map(|(b, _)| b)
                        .unwrap_or(s.len())
                };
                s[start_byte..end_byte].to_string()
            };
            vm.alloc_string(sub)
        },
    );
    vm.register_native(
        "make-string",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let len = vm.expect_non_negative_int(args[0], "make-string")?;
            let ch = if args.len() == 2 {
                vm.expect_char(args[1], "make-string")?
            } else {
                ' '
            };
            let byte_len_sat = len.saturating_mul(ch.len_utf8());
            vm.reserve_memory_budget(32usize.saturating_add(byte_len_sat), &[])?;
            let byte_len = len.checked_mul(ch.len_utf8()).ok_or_else(|| {
                vm.runtime_error(format!(
                    "make-string: cannot allocate string of length {len}"
                ))
            })?;
            let mut s = String::new();
            s.try_reserve_exact(byte_len).map_err(|_| {
                vm.runtime_error(format!(
                    "make-string: cannot allocate string of length {len}"
                ))
            })?;
            s.extend(std::iter::repeat_n(ch, len));
            vm.alloc_string(s)
        },
    );
    vm.register_native(
        "string",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut s = String::with_capacity(args.len());
            for &arg in args {
                s.push(vm.expect_char(arg, "string")?);
            }
            vm.alloc_string(s)
        },
    );

    type StrCmp = fn(&str, &str) -> bool;
    let str_cmps: &[(&str, StrCmp)] = &[
        ("string=?", |a, b| a == b),
        ("string<?", |a, b| a < b),
        ("string>?", |a, b| a > b),
        ("string<=?", |a, b| a <= b),
        ("string>=?", |a, b| a >= b),
        ("string-ci=?", |a, b| {
            if a.is_ascii() && b.is_ascii() {
                a.eq_ignore_ascii_case(b)
            } else {
                a.to_lowercase() == b.to_lowercase()
            }
        }),
    ];
    for &(name, cmp) in str_cmps {
        vm.register_native(
            name,
            NativeArity::AtLeast(2),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                // Validate all arguments are strings while comparing adjacent pairs without cloning.
                let mut prev = vm.expect_str(args[0], name)?;
                for &arg in &args[1..] {
                    let cur = vm.expect_str(arg, name)?;
                    if !cmp(prev, cur) {
                        // Still validate remaining args for consistent type errors if desired? R7RS allows early exit once checked.
                        return Ok(Value::FALSE);
                    }
                    prev = cur;
                }
                Ok(Value::TRUE)
            },
        );
    }

    vm.register_native(
        "string-upcase",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "string-upcase")?.to_uppercase();
            vm.alloc_string(s)
        },
    );
    vm.register_native(
        "string-downcase",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "string-downcase")?.to_lowercase();
            vm.alloc_string(s)
        },
    );
    for &name in &["string-trim", "trim"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let s = vm.expect_str(args[0], name)?.trim().to_string();
                vm.alloc_string(s)
            },
        );
    }
    for &name in &["string-trim-start", "trim-start"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let s = vm.expect_str(args[0], name)?.trim_start().to_string();
                vm.alloc_string(s)
            },
        );
    }
    for &name in &["string-trim-end", "trim-end"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let s = vm.expect_str(args[0], name)?.trim_end().to_string();
                vm.alloc_string(s)
            },
        );
    }
    vm.register_native(
        "string-replace",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let out_len = {
                let s = vm.expect_str(args[0], "string-replace")?;
                let from = vm.expect_str(args[1], "string-replace")?;
                let to = vm.expect_str(args[2], "string-replace")?;
                if from.is_empty() {
                    let insertions = s.chars().count().saturating_add(1);
                    s.len().saturating_add(insertions.saturating_mul(to.len()))
                } else {
                    let matches = s.matches(from).count();
                    let removed = matches.saturating_mul(from.len());
                    let added = matches.saturating_mul(to.len());
                    s.len().saturating_sub(removed).saturating_add(added)
                }
            };
            vm.reserve_memory_budget(32usize.saturating_add(out_len), args)?;
            let out = {
                let s = vm.expect_str(args[0], "string-replace")?;
                let from = vm.expect_str(args[1], "string-replace")?;
                let to = vm.expect_str(args[2], "string-replace")?;
                s.replace(from, to)
            };
            vm.alloc_string(out)
        },
    );
    vm.register_native(
        "split-whitespace",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let parts: Vec<String> = vm
                .expect_str(args[0], "split-whitespace")?
                .split_whitespace()
                .map(str::to_string)
                .collect();
            vm.heap.disable_gc();
            let res = (|| {
                let mut vals = Vec::with_capacity(parts.len());
                for p in parts {
                    vals.push(vm.heap.make_string(p)?);
                }
                vm.heap.make_list(&vals)
            })();
            vm.heap.enable_gc();
            res
        },
    );
    vm.register_native(
        "int->string",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let radix_i64 = if args.len() == 2 {
                vm.expect_int(args[1], "int->string")?
            } else {
                10
            };
            if !(2..=36).contains(&radix_i64) {
                return Err(vm.runtime_error("int->string: radix must be between 2 and 36"));
            }
            let radix = radix_i64 as u32;
            let s = if let Some(b) = vm.heap.bigint_value(args[0]) {
                b.to_string_radix(radix)
            } else if let Some(f) = args[0].as_float()
                && f.is_finite()
                && f.fract() == 0.0
                && radix == 10
            {
                (f as i64).to_string()
            } else {
                return Err(SchemeError::type_err(
                    "integer",
                    vm.type_name(args[0]),
                    Some("int->string"),
                    vm.current_span(),
                ));
            };
            vm.alloc_string(s)
        },
    );
    vm.register_native(
        "to-string",
        NativeArity::AtLeast(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut out = String::new();
            for &arg in args {
                if let Some(s) = vm.heap.as_string(arg) {
                    out.push_str(s);
                } else if let Some(ch) = arg.as_char() {
                    out.push(ch);
                } else {
                    out.push_str(&vm.format_value(arg, true));
                }
            }
            vm.alloc_string(out)
        },
    );
    for &name in &["string-split", "split-many"] {
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let parts: Vec<String> = {
                    let s = vm.expect_str(args[0], name)?;
                    let sep = vm.expect_str(args[1], name)?;
                    if sep.is_empty() {
                        s.chars().map(|c| c.to_string()).collect()
                    } else {
                        s.split(sep).map(str::to_string).collect()
                    }
                };
                vm.heap.disable_gc();
                let res = (|| {
                    let mut vals = Vec::with_capacity(parts.len());
                    for p in parts {
                        vals.push(vm.heap.make_string(p)?);
                    }
                    vm.heap.make_list(&vals)
                })();
                vm.heap.enable_gc();
                res
            },
        );
    }
    vm.register_native(
        "string-contains?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "string-contains?")?;
            let sub = vm.expect_str(args[1], "string-contains?")?;
            Ok(Value::from_bool(sub.is_empty() || s.contains(sub)))
        },
    );
    vm.register_native(
        "starts-with?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "starts-with?")?;
            let p = vm.expect_str(args[1], "starts-with?")?;
            Ok(Value::from_bool(s.starts_with(p)))
        },
    );
    vm.register_native(
        "ends-with?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "ends-with?")?;
            let p = vm.expect_str(args[1], "ends-with?")?;
            Ok(Value::from_bool(s.ends_with(p)))
        },
    );
    vm.register_native(
        "string->list",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let chars: Vec<Value> = vm
                .expect_str(args[0], "string->list")?
                .chars()
                .map(Value::from_char)
                .collect();
            vm.alloc_with_gc(|h| h.make_list(&chars))
        },
    );
    vm.register_native(
        "list->string",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let elems = vm.list_to_vec(args[0], "list->string")?;
            let mut s = String::with_capacity(elems.len());
            for e in elems {
                s.push(vm.expect_char(e, "list->string")?);
            }
            vm.alloc_string(s)
        },
    );
    vm.register_native(
        "symbol->string",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let id = vm.expect_symbol_id(args[0], "symbol->string")?;
            let name = vm.interner.name(id).to_string();
            vm.alloc_string(name)
        },
    );
    vm.register_native(
        "string->symbol",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let id = {
                let s = vm.expect_str(args[0], "string->symbol")?;
                if let Some(existing) = vm.interner.lookup(s) {
                    existing
                } else {
                    let owned = s.to_string();
                    vm.interner.intern(&owned)
                }
            };
            Ok(Value::from_symbol(id))
        },
    );
    for &name in &["string->utf8", "string->bytes"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let bytes = vm.expect_str(args[0], name)?.as_bytes().to_vec();
                vm.alloc_bytevector(bytes)
            },
        );
    }
    for &name in &["utf8->string", "bytes->string"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let s = {
                    let bytes = vm.heap.as_bytevector(args[0]).ok_or_else(|| {
                        SchemeError::type_err(
                            "bytevector",
                            vm.type_name(args[0]),
                            Some(name),
                            vm.current_span(),
                        )
                    })?;
                    String::from_utf8_lossy(bytes).into_owned()
                };
                vm.alloc_string(s)
            },
        );
    }
}

fn install_characters(vm: &mut VM) {
    vm.register_native(
        "char->integer",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let ch = vm.expect_char(args[0], "char->integer")?;
            vm.alloc_with_gc(|h| h.make_int(ch as u32 as i64))
        },
    );
    vm.register_native(
        "integer->char",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(n) = vm.heap.int_value(args[0])
                && (0..=0x10_FFFF).contains(&n)
                && let Some(ch) = char::from_u32(n as u32)
            {
                return Ok(Value::from_char(ch));
            }
            Err(SchemeError::type_err(
                "valid Unicode scalar value",
                vm.type_name(args[0]),
                Some("integer->char"),
                vm.current_span(),
            ))
        },
    );

    type CharCmp = fn(u32, u32) -> bool;
    let char_cmps: &[(&str, bool, CharCmp)] = &[
        ("char=?", false, |a, b| a == b),
        ("char<?", false, |a, b| a < b),
        ("char>?", false, |a, b| a > b),
        ("char<=?", false, |a, b| a <= b),
        ("char>=?", false, |a, b| a >= b),
        ("char-ci=?", true, |a, b| a == b),
        ("char-ci<?", true, |a, b| a < b),
        ("char-ci>?", true, |a, b| a > b),
        ("char-ci<=?", true, |a, b| a <= b),
        ("char-ci>=?", true, |a, b| a >= b),
    ];
    for &(name, ci, cmp) in char_cmps {
        vm.register_native(
            name,
            NativeArity::AtLeast(2),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let mut vals = Vec::with_capacity(args.len());
                for &arg in args {
                    let c = vm.expect_char(arg, name)?;
                    let v = if ci {
                        c.to_lowercase().next().unwrap_or(c) as u32
                    } else {
                        c as u32
                    };
                    vals.push(v);
                }
                for w in vals.windows(2) {
                    if !cmp(w[0], w[1]) {
                        return Ok(Value::FALSE);
                    }
                }
                Ok(Value::TRUE)
            },
        );
    }

    type CharPred = fn(char) -> bool;
    let char_preds: &[(&str, CharPred)] = &[
        ("char-alphabetic?", char::is_alphabetic),
        ("char-numeric?", char::is_numeric),
        ("char-whitespace?", char::is_whitespace),
        ("char-upper-case?", char::is_uppercase),
        ("char-lower-case?", char::is_lowercase),
    ];
    for &(name, pred) in char_preds {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| Ok(Value::from_bool(pred(vm.expect_char(args[0], name)?))),
        );
    }

    vm.register_native(
        "char-upcase",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let c = vm.expect_char(args[0], "char-upcase")?;
            let mut up = c.to_uppercase();
            let mapped = match (up.next(), up.next()) {
                (Some(ch), None) => ch,
                _ => c,
            };
            Ok(Value::from_char(mapped))
        },
    );
    vm.register_native(
        "char-downcase",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let c = vm.expect_char(args[0], "char-downcase")?;
            let mut lo = c.to_lowercase();
            let mapped = match (lo.next(), lo.next()) {
                (Some(ch), None) => ch,
                _ => c,
            };
            Ok(Value::from_char(mapped))
        },
    );
}
