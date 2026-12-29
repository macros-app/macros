use std::collections::HashMap;

use crate::frontend::SchemeError;
use crate::runtime::VM;
use crate::value::Value;
use crate::value::heap_objects::{
    ControlPrimitiveKind, HashKeyBorrow, HashMapObject, HeapObject, NativeArity,
};

pub fn install(vm: &mut VM) {
    install_pairs_and_lists(vm);
    install_vectors_and_bytevectors(vm);
    install_hash_maps(vm);
    install_boxes(vm);
}

fn install_pairs_and_lists(vm: &mut VM) {
    vm.register_native(
        "cons",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| vm.alloc_with_gc(|h| h.make_pair(args[0], args[1])),
    );
    vm.register_native(
        "car",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            vm.expect_pair(args[0], "car")?;
            Ok(vm.heap.pair_car(args[0]))
        },
    );
    vm.register_native(
        "cdr",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            vm.expect_pair(args[0], "cdr")?;
            Ok(vm.heap.pair_cdr(args[0]))
        },
    );
    vm.register_native(
        "set-car!",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            vm.expect_pair(args[0], "set-car!")?;
            vm.heap.set_pair_car(args[0], args[1]);
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "set-cdr!",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            vm.expect_pair(args[0], "set-cdr!")?;
            vm.heap.set_pair_cdr(args[0], args[1]);
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "list",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| vm.alloc_with_gc(|h| h.make_list(args)),
    );
    vm.register_native(
        "length",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut cur = args[0];
            let mut slow = args[0];
            let mut step = false;
            let mut count: i64 = 0;
            while !cur.is_nil() {
                if !cur.is_pair() {
                    return Err(SchemeError::type_err(
                        "proper list",
                        vm.type_name(cur),
                        Some("length"),
                        vm.current_span(),
                    ));
                }
                cur = vm.heap.pair_cdr(cur);
                count += 1;
                if step {
                    slow = vm.heap.pair_cdr(slow);
                    if cur.raw_bits == slow.raw_bits {
                        return Err(SchemeError::type_err(
                            "proper (acyclic) list",
                            "cyclic list",
                            Some("length"),
                            vm.current_span(),
                        ));
                    }
                }
                step = !step;
            }
            vm.alloc_with_gc(|h| h.make_int(count))
        },
    );
    vm.register_native(
        "reverse",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut items = vm.list_to_vec(args[0], "reverse")?;
            items.reverse();
            vm.alloc_with_gc(|h| h.make_list(&items))
        },
    );
    vm.register_native(
        "append",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.is_empty() {
                return Ok(Value::NIL);
            }
            if args.len() == 1 {
                return Ok(args[0]);
            }
            let mut prefix = Vec::new();
            for &arg in &args[..args.len() - 1] {
                prefix.extend(vm.list_to_vec(arg, "append")?);
            }
            let tail = args[args.len() - 1];
            vm.heap.disable_gc();
            let res = (|| {
                let mut cur = tail;
                for &elem in prefix.iter().rev() {
                    cur = vm.heap.make_pair(elem, cur)?;
                }
                Ok(cur)
            })();
            vm.heap.enable_gc();
            res
        },
    );
    vm.register_native(
        "list-ref",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let idx = vm.expect_non_negative_int(args[1], "list-ref")?;
            let mut cur = args[0];
            for _ in 0..idx {
                if !cur.is_pair() {
                    return Err(vm.runtime_error(format!("list-ref: index {idx} out of bounds")));
                }
                cur = vm.heap.pair_cdr(cur);
            }
            if !cur.is_pair() {
                return Err(vm.runtime_error(format!("list-ref: index {idx} out of bounds")));
            }
            Ok(vm.heap.pair_car(cur))
        },
    );
    vm.register_native(
        "list-tail",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let idx = vm.expect_non_negative_int(args[1], "list-tail")?;
            let mut cur = args[0];
            for _ in 0..idx {
                if !cur.is_pair() {
                    return Err(vm.runtime_error(format!("list-tail: index {idx} out of bounds")));
                }
                cur = vm.heap.pair_cdr(cur);
            }
            Ok(cur)
        },
    );

    type EqPred = fn(&VM, Value, Value) -> bool;
    let member_fns: &[(&str, EqPred)] = &[
        ("memq", |_, a, b| a.raw_bits == b.raw_bits),
        ("memv", |vm, a, b| vm.eqv(a, b)),
        ("member", |vm, a, b| vm.equal(a, b)),
    ];
    for &(name, eq) in member_fns {
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let mut cur = args[1];
                let mut slow = args[1];
                let mut step = false;
                while cur.is_pair() {
                    if eq(vm, args[0], vm.heap.pair_car(cur)) {
                        return Ok(cur);
                    }
                    cur = vm.heap.pair_cdr(cur);
                    if step {
                        slow = vm.heap.pair_cdr(slow);
                        if cur.raw_bits == slow.raw_bits {
                            return Ok(Value::FALSE);
                        }
                    }
                    step = !step;
                }
                Ok(Value::FALSE)
            },
        );
    }

    let assoc_fns: &[(&str, EqPred)] = &[
        ("assq", |_, a, b| a.raw_bits == b.raw_bits),
        ("assv", |vm, a, b| vm.eqv(a, b)),
        ("assoc", |vm, a, b| vm.equal(a, b)),
    ];
    for &(name, eq) in assoc_fns {
        vm.register_native(
            name,
            NativeArity::Exact(2),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let mut cur = args[1];
                let mut slow = args[1];
                let mut step = false;
                while cur.is_pair() {
                    let item = vm.heap.pair_car(cur);
                    if item.is_pair() && eq(vm, args[0], vm.heap.pair_car(item)) {
                        return Ok(item);
                    }
                    cur = vm.heap.pair_cdr(cur);
                    if step {
                        slow = vm.heap.pair_cdr(slow);
                        if cur.raw_bits == slow.raw_bits {
                            return Ok(Value::FALSE);
                        }
                    }
                    step = !step;
                }
                Ok(Value::FALSE)
            },
        );
    }

    // Steel-ergonomic list helpers
    vm.register_native(
        "empty?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_nil())),
    );
    vm.register_native(
        "push-back",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut items = vm.list_to_vec(args[0], "push-back")?;
            items.push(args[1]);
            vm.alloc_with_gc(|h| h.make_list(&items))
        },
    );
    vm.register_native(
        "sort",
        NativeArity::Range(1, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let items = vm.list_to_vec(args[0], "sort")?;
            if items.len() <= 1 {
                return vm.alloc_with_gc(|h| h.make_list(&items));
            }
            let cmp = match args.len() {
                1 => None,
                2 => Some(args[1]),
                3 => Some(args[2]), // supports `(sort lst #:comparator fn)`
                _ => unreachable!(),
            };
            // Root all list elements (and comparator, if any) once for the entire
            // sort so custom comparators that trigger GC cannot collect them,
            // while keeping merge sort strictly O(n log n).
            let mut root_count = items.len();
            for &v in &items {
                vm.heap.push_temp_root(v);
            }
            if let Some(cmp_fn) = cmp {
                vm.heap.push_temp_root(cmp_fn);
                root_count += 1;
            }
            let sorted_res = merge_sort_values(vm, items, cmp);
            let list_res = sorted_res.and_then(|sorted| vm.alloc_with_gc(|h| h.make_list(&sorted)));
            for _ in 0..root_count {
                vm.heap.pop_temp_root();
            }
            list_res
        },
    );
}

fn merge_sort_values(
    vm: &mut VM,
    items: Vec<Value>,
    cmp: Option<Value>,
) -> crate::frontend::SchemeResult<Vec<Value>> {
    if items.len() <= 1 {
        return Ok(items);
    }
    let mid = items.len() / 2;
    let right_in = items[mid..].to_vec();
    let left_in = items[..mid].to_vec();
    let left = merge_sort_values(vm, left_in, cmp)?;
    let right = merge_sort_values(vm, right_in, cmp)?;

    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < left.len() && j < right.len() {
        let take_right = if let Some(cmp_fn) = cmp {
            // Stable merge sort: take `right[j]` before `left[i]` only when `cmp(right[j], left[i])` is truthy.
            vm.call_function(cmp_fn, &[right[j], left[i]])?.is_truthy()
        } else {
            default_less_than(vm, right[j], left[i])?
        };
        if take_right {
            out.push(right[j]);
            j += 1;
        } else {
            out.push(left[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&left[i..]);
    out.extend_from_slice(&right[j..]);
    Ok(out)
}

fn default_less_than(vm: &VM, a: Value, b: Value) -> crate::frontend::SchemeResult<bool> {
    if a.is_number() && b.is_number() {
        return Ok(vm.numeric_compare(a, b)? == Some(std::cmp::Ordering::Less));
    }
    if let (Some(sa), Some(sb)) = (vm.heap.as_string(a), vm.heap.as_string(b)) {
        return Ok(sa < sb);
    }
    if let (Some(ca), Some(cb)) = (a.as_char(), b.as_char()) {
        return Ok(ca < cb);
    }
    Ok(vm.format_value(a, false) < vm.format_value(b, false))
}

fn install_vectors_and_bytevectors(vm: &mut VM) {
    for &name in &["vector", "mutable-vector"] {
        vm.register_native(
            name,
            NativeArity::AtLeast(0),
            ControlPrimitiveKind::None,
            None,
            |vm, args| vm.alloc_with_gc(|h| h.make_vector(args.to_vec())),
        );
    }
    vm.register_native(
        "make-vector",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let len = vm.expect_non_negative_int(args[0], "make-vector")?;
            let fill = if args.len() == 2 {
                args[1]
            } else {
                Value::VOID
            };
            let estimated =
                32usize.saturating_add(len.saturating_mul(std::mem::size_of::<Value>()));
            vm.reserve_memory_budget(estimated, &[fill])?;
            let mut items = Vec::new();
            items.try_reserve_exact(len).map_err(|_| {
                vm.runtime_error(format!(
                    "make-vector: cannot allocate vector of length {len}"
                ))
            })?;
            items.resize(len, fill);
            vm.alloc_heap_object(HeapObject::Vector(items))
        },
    );
    vm.register_native(
        "vector-length",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let len = vm
                .heap
                .as_vector(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "vector",
                        vm.type_name(args[0]),
                        Some("vector-length"),
                        vm.current_span(),
                    )
                })?
                .len() as i64;
            vm.alloc_with_gc(|h| h.make_int(len))
        },
    );
    vm.register_native(
        "vector-ref",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let k = vm.expect_int(args[1], "vector-ref")?;
            let vec = vm.heap.as_vector(args[0]).ok_or_else(|| {
                SchemeError::type_err(
                    "vector",
                    vm.type_name(args[0]),
                    Some("vector-ref"),
                    vm.current_span(),
                )
            })?;
            if k < 0 || (k as usize) >= vec.len() {
                return Err(vm.runtime_error(format!("vector-ref: index {k} out of range")));
            }
            Ok(vec[k as usize])
        },
    );
    vm.register_native(
        "vector-set!",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let k = vm.expect_int(args[1], "vector-set!")?;
            let actual = vm.type_name(args[0]);
            let span = vm.current_span();
            let vec = vm.heap.as_vector_mut(args[0]).ok_or_else(|| {
                SchemeError::type_err("vector", actual, Some("vector-set!"), span)
            })?;
            if k < 0 || (k as usize) >= vec.len() {
                return Err(vm.runtime_error(format!("vector-set!: index {k} out of range")));
            }
            vec[k as usize] = args[2];
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "vector->list",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let elems = vm
                .heap
                .as_vector(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "vector",
                        vm.type_name(args[0]),
                        Some("vector->list"),
                        vm.current_span(),
                    )
                })?
                .clone();
            vm.alloc_with_gc(|h| h.make_list(&elems))
        },
    );
    for &name in &["list->vector", "list->mutable-vector"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let elems = vm.list_to_vec(args[0], name)?;
                vm.alloc_with_gc(|h| h.make_vector(elems.clone()))
            },
        );
    }
    vm.register_native(
        "vector-push!",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let actual = vm.type_name(args[0]);
            let span = vm.current_span();
            let new_bytes = {
                let vec = vm.heap.as_vector_mut(args[0]).ok_or_else(|| {
                    SchemeError::type_err("vector", actual, Some("vector-push!"), span)
                })?;
                vec.push(args[1]);
                32 + vec.len() * 8
            };
            vm.heap.adjust_slot_bytes(args[0], new_bytes)?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "bytes->list",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let bytes = vm
                .heap
                .as_bytevector(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "bytevector",
                        vm.type_name(args[0]),
                        Some("bytes->list"),
                        vm.current_span(),
                    )
                })?
                .clone();
            let vals: Vec<Value> = bytes
                .into_iter()
                .map(|b| Value::from_fixnum_unchecked(b as i64))
                .collect();
            vm.alloc_with_gc(|h| h.make_list(&vals))
        },
    );
    vm.register_native(
        "list->bytes",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let items = vm.list_to_vec(args[0], "list->bytes")?;
            let mut bytes = Vec::with_capacity(items.len());
            for a in items {
                let Some(n) = vm.heap.int_value(a) else {
                    return Err(SchemeError::type_err(
                        "byte (0..255)",
                        vm.type_name(a),
                        Some("list->bytes"),
                        vm.current_span(),
                    ));
                };
                if !(0..=255).contains(&n) {
                    return Err(SchemeError::type_err(
                        "byte (0..255)",
                        vm.type_name(a),
                        Some("list->bytes"),
                        vm.current_span(),
                    ));
                }
                bytes.push(n as u8);
            }
            vm.alloc_bytevector(bytes)
        },
    );

    vm.register_native(
        "bytevector",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut bytes = Vec::with_capacity(args.len());
            for &a in args {
                let Some(n) = vm.heap.int_value(a) else {
                    return Err(SchemeError::type_err(
                        "byte (0..255)",
                        vm.type_name(a),
                        Some("bytevector"),
                        vm.current_span(),
                    ));
                };
                if !(0..=255).contains(&n) {
                    return Err(SchemeError::type_err(
                        "byte (0..255)",
                        vm.type_name(a),
                        Some("bytevector"),
                        vm.current_span(),
                    ));
                }
                bytes.push(n as u8);
            }
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    for &name in &["bytevector-length", "bytes-length"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let len = vm
                    .heap
                    .as_bytevector(args[0])
                    .ok_or_else(|| {
                        SchemeError::type_err(
                            "bytevector",
                            vm.type_name(args[0]),
                            Some(name),
                            vm.current_span(),
                        )
                    })?
                    .len() as i64;
                vm.alloc_with_gc(|h| h.make_int(len))
            },
        );
    }
    vm.register_native(
        "bytevector-u8-ref",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let k = vm.expect_int(args[1], "bytevector-u8-ref")?;
            let bv = vm.heap.as_bytevector(args[0]).ok_or_else(|| {
                SchemeError::type_err(
                    "bytevector",
                    vm.type_name(args[0]),
                    Some("bytevector-u8-ref"),
                    vm.current_span(),
                )
            })?;
            if k < 0 || (k as usize) >= bv.len() {
                return Err(vm.runtime_error(format!("bytevector-u8-ref: index {k} out of range")));
            }
            Ok(Value::from_fixnum_unchecked(bv[k as usize] as i64))
        },
    );
    vm.register_native(
        "bytevector-u8-set!",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let k = vm.expect_int(args[1], "bytevector-u8-set!")?;
            let b = vm.expect_int(args[2], "bytevector-u8-set!")?;
            let actual = vm.type_name(args[0]);
            let span = vm.current_span();
            let bv = vm.heap.as_bytevector_mut(args[0]).ok_or_else(|| {
                SchemeError::type_err("bytevector", actual, Some("bytevector-u8-set!"), span)
            })?;
            if k < 0 || (k as usize) >= bv.len() || !(0..=255).contains(&b) {
                return Err(vm.runtime_error("bytevector-u8-set!: invalid index or byte"));
            }
            bv[k as usize] = b as u8;
            Ok(Value::VOID)
        },
    );
}

fn install_hash_maps(vm: &mut VM) {
    vm.register_native(
        "hash",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if !args.len().is_multiple_of(2) {
                return Err(SchemeError::arity(
                    "hash",
                    "even number of",
                    args.len(),
                    vm.current_span(),
                ));
            }
            let mut entries = HashMap::with_capacity(args.len() / 2);
            let mut i = 0;
            while i < args.len() {
                entries.insert(vm.heap.hash_key(args[i]), (args[i], args[i + 1]));
                i += 2;
            }
            vm.alloc_heap_object(HeapObject::HashMap(Box::new(HashMapObject { entries })))
        },
    );
    vm.register_native(
        "make-hash",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.alloc_heap_object(HeapObject::HashMap(Box::new(HashMapObject {
                entries: HashMap::new(),
            })))
        },
    );
    for &name in &["hash-ref", "hash-get"] {
        vm.register_native(
            name,
            NativeArity::Range(2, 3),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let key = vm.heap.hash_key_ref(args[1]);
                let hm = vm.heap.as_hash_map(args[0]).ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some(name),
                        vm.current_span(),
                    )
                })?;
                if let Some(&(_, v)) = hm.get_by_ref(key) {
                    return Ok(v);
                }
                if args.len() == 3 {
                    return Ok(args[2]);
                }
                Err(vm.runtime_error(format!(
                    "{name}: key not found: {}",
                    vm.format_value(args[1], true)
                )))
            },
        );
    }
    vm.register_native(
        "hash-try-get",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = vm.heap.hash_key_ref(args[1]);
            let hm = vm.heap.as_hash_map(args[0]).ok_or_else(|| {
                SchemeError::type_err(
                    "hash-map",
                    vm.type_name(args[0]),
                    Some("hash-try-get"),
                    vm.current_span(),
                )
            })?;
            Ok(hm.get_by_ref(key).map(|&(_, v)| v).unwrap_or(Value::FALSE))
        },
    );
    vm.register_native(
        "hash-insert",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = vm.heap.hash_key(args[1]);
            let mut copy = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some("hash-insert"),
                        vm.current_span(),
                    )
                })?
                .entries
                .clone();
            copy.insert(key, (args[1], args[2]));
            vm.alloc_heap_object(HeapObject::HashMap(Box::new(HashMapObject {
                entries: copy,
            })))
        },
    );
    vm.register_native(
        "hash-remove",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut copy = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some("hash-remove"),
                        vm.current_span(),
                    )
                })?
                .entries
                .clone();
            let key = vm.heap.hash_key_ref(args[1]);
            copy.remove(&key as &dyn HashKeyBorrow);
            vm.alloc_heap_object(HeapObject::HashMap(Box::new(HashMapObject {
                entries: copy,
            })))
        },
    );
    vm.register_native(
        "hash-set!",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = vm.heap.hash_key(args[1]);
            let actual = vm.type_name(args[0]);
            let span = vm.current_span();
            let new_bytes = {
                let hm = vm.heap.as_hash_map_mut(args[0]).ok_or_else(|| {
                    SchemeError::type_err("hash-map", actual, Some("hash-set!"), span)
                })?;
                hm.entries.insert(key, (args[1], args[2]));
                64 + hm.entries.len() * 48
            };
            vm.heap.adjust_slot_bytes(args[0], new_bytes)?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "hash-contains?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = vm.heap.hash_key_ref(args[1]);
            let hm = vm.heap.as_hash_map(args[0]).ok_or_else(|| {
                SchemeError::type_err(
                    "hash-map",
                    vm.type_name(args[0]),
                    Some("hash-contains?"),
                    vm.current_span(),
                )
            })?;
            Ok(Value::from_bool(hm.contains_by_ref(key)))
        },
    );
    vm.register_native(
        "hash-length",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let len = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some("hash-length"),
                        vm.current_span(),
                    )
                })?
                .entries
                .len() as i64;
            vm.alloc_with_gc(|h| h.make_int(len))
        },
    );
    for &name in &["hash-keys", "hash-keys->list"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let keys: Vec<Value> = vm
                    .heap
                    .as_hash_map(args[0])
                    .ok_or_else(|| {
                        SchemeError::type_err(
                            "hash-map",
                            vm.type_name(args[0]),
                            Some(name),
                            vm.current_span(),
                        )
                    })?
                    .entries
                    .values()
                    .map(|&(k, _)| k)
                    .collect();
                vm.alloc_with_gc(|h| h.make_list(&keys))
            },
        );
    }
    for &name in &["hash-values", "hash-values->list"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let vals: Vec<Value> = vm
                    .heap
                    .as_hash_map(args[0])
                    .ok_or_else(|| {
                        SchemeError::type_err(
                            "hash-map",
                            vm.type_name(args[0]),
                            Some(name),
                            vm.current_span(),
                        )
                    })?
                    .entries
                    .values()
                    .map(|&(_, v)| v)
                    .collect();
                vm.alloc_with_gc(|h| h.make_list(&vals))
            },
        );
    }
    vm.register_native(
        "hash->list",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pairs: Vec<(Value, Value)> = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some("hash->list"),
                        vm.current_span(),
                    )
                })?
                .entries
                .values()
                .copied()
                .collect();
            vm.heap.disable_gc();
            let res = (|| {
                let mut list_items = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    list_items.push(vm.heap.make_pair(k, v)?);
                }
                vm.heap.make_list(&list_items)
            })();
            vm.heap.enable_gc();
            res
        },
    );
    vm.register_native(
        "hash-empty?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let empty = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some("hash-empty?"),
                        vm.current_span(),
                    )
                })?
                .entries
                .is_empty();
            Ok(Value::from_bool(empty))
        },
    );
    vm.register_native(
        "hash-union",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut merged = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map",
                        vm.type_name(args[0]),
                        Some("hash-union"),
                        vm.current_span(),
                    )
                })?
                .entries
                .clone();
            let rhs = vm.heap.as_hash_map(args[1]).ok_or_else(|| {
                SchemeError::type_err(
                    "hash-map",
                    vm.type_name(args[1]),
                    Some("hash-union"),
                    vm.current_span(),
                )
            })?;
            for (k, v) in &rhs.entries {
                merged.insert(k.clone(), *v);
            }
            vm.alloc_heap_object(HeapObject::HashMap(Box::new(HashMapObject {
                entries: merged,
            })))
        },
    );
}

fn install_boxes(vm: &mut VM) {
    vm.register_native(
        "box",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| vm.alloc_with_gc(|h| h.make_box(args[0])),
    );
    vm.register_native(
        "unbox",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if !args[0].is_box() {
                return Err(SchemeError::type_err(
                    "box",
                    vm.type_name(args[0]),
                    Some("unbox"),
                    vm.current_span(),
                ));
            }
            Ok(vm.heap.box_value(args[0]))
        },
    );
    vm.register_native(
        "set-box!",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if !args[0].is_box() {
                return Err(SchemeError::type_err(
                    "box",
                    vm.type_name(args[0]),
                    Some("set-box!"),
                    vm.current_span(),
                ));
            }
            vm.heap.set_box_value(args[0], args[1]);
            Ok(Value::VOID)
        },
    );
}
