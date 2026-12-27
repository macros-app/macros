use std::collections::HashMap;
use std::sync::Arc;

use crate::frontend::datum::{Datum, DatumKind, SyntaxSymbol};
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};
use crate::runtime::VM;
use crate::runtime::sandbox::FilesystemPolicy;
use crate::value::Value;
use crate::value::heap_objects::*;

/// Runtime error object passed to `with-handler` and inspected with `error-object?` / `error-object-message`.
#[derive(Debug, Clone)]
pub struct SchemeErrorObject {
    pub message: String,
}

impl UserData for SchemeErrorObject {
    fn type_name() -> &'static str {
        "error-object"
    }

    fn scheme_type_name(&self) -> &'static str {
        "error-object"
    }

    fn scheme_display(&self) -> String {
        self.message.clone()
    }
}

fn value_to_datum(vm: &VM, value: Value, depth: usize) -> SchemeResult<Datum> {
    let mut active = std::collections::HashSet::new();
    value_to_datum_inner(vm, value, depth, &mut active)
}

fn value_to_datum_inner(
    vm: &VM,
    value: Value,
    depth: usize,
    active: &mut std::collections::HashSet<u64>,
) -> SchemeResult<Datum> {
    if depth > 256 {
        return Err(vm.runtime_error("eval: maximum nesting depth exceeded"));
    }
    let span = SourceSpan::synthetic();
    if value.is_nil() {
        return Ok(Datum::list(Vec::new(), span));
    }
    if let Some(b) = value.as_bool() {
        return Ok(Datum::new(DatumKind::Bool(b), span));
    }
    if let Some(i) = vm.heap.int_value(value) {
        return Ok(Datum::new(DatumKind::Int(i), span));
    }
    if let Some(b) = vm.heap.as_bigint(value) {
        return Ok(Datum::new(DatumKind::BigInt(b.clone()), span));
    }
    if let Some(r) = vm.heap.as_rational(value) {
        return Ok(Datum::new(
            DatumKind::Rational(r.numerator.clone(), r.denominator.clone()),
            span,
        ));
    }
    if let Some(f) = value.as_float() {
        return Ok(Datum::new(DatumKind::Float(f), span));
    }
    if let Some(c) = value.as_char() {
        return Ok(Datum::new(DatumKind::Char(c), span));
    }
    if let Some(id) = value.as_symbol_id() {
        return Ok(Datum::new(
            DatumKind::Symbol(SyntaxSymbol::new(vm.interner.name(id))),
            span,
        ));
    }
    if let Some(s) = vm.heap.as_string(value) {
        return Ok(Datum::new(DatumKind::String(s.to_string()), span));
    }
    if value.is_pair() {
        let mut elems = Vec::new();
        let mut spine_nodes = Vec::new();
        let mut cur = value;
        while cur.is_pair() {
            if !active.insert(cur.raw_bits) {
                for node in spine_nodes {
                    active.remove(&node);
                }
                return Err(vm.runtime_error("eval: cyclic datum cannot be evaluated"));
            }
            spine_nodes.push(cur.raw_bits);
            match value_to_datum_inner(vm, vm.heap.pair_car(cur), depth + 1, active) {
                Ok(elem) => elems.push(elem),
                Err(e) => {
                    for node in spine_nodes {
                        active.remove(&node);
                    }
                    return Err(e);
                }
            }
            cur = vm.heap.pair_cdr(cur);
        }
        let result = if cur.is_nil() {
            Ok(Datum::list(elems, span))
        } else {
            value_to_datum_inner(vm, cur, depth + 1, active)
                .map(|tail| Datum::new(DatumKind::DottedList(elems, Box::new(tail)), span))
        };
        for node in spine_nodes {
            active.remove(&node);
        }
        return result;
    }
    if let Some(vec) = vm.heap.as_vector(value) {
        if !active.insert(value.raw_bits) {
            return Err(vm.runtime_error("eval: cyclic datum cannot be evaluated"));
        }
        let mut elems = Vec::with_capacity(vec.len());
        for &e in vec {
            match value_to_datum_inner(vm, e, depth + 1, active) {
                Ok(elem) => elems.push(elem),
                Err(err) => {
                    active.remove(&value.raw_bits);
                    return Err(err);
                }
            }
        }
        active.remove(&value.raw_bits);
        return Ok(Datum::new(DatumKind::Vector(elems), span));
    }
    if let Some(bv) = vm.heap.as_bytevector(value) {
        return Ok(Datum::new(DatumKind::Bytevector(bv.clone()), span));
    }
    Err(SchemeError::type_err(
        "evaluable datum",
        vm.type_name(value),
        Some("eval"),
        vm.current_span(),
    ))
}

pub fn install(vm: &mut VM) {
    install_equivalence_and_predicates(vm);
    install_structs(vm);
    install_continuations_and_exceptions(vm);
}

fn install_equivalence_and_predicates(vm: &mut VM) {
    vm.register_native(
        "eq?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].raw_bits == args[1].raw_bits)),
    );
    vm.register_native(
        "eqv?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| Ok(Value::from_bool(vm.eqv(args[0], args[1]))),
    );
    vm.register_native(
        "equal?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| Ok(Value::from_bool(vm.equal(args[0], args[1]))),
    );
    vm.register_native(
        "not",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(!args[0].is_truthy())),
    );
    vm.register_native(
        "boolean?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_bool())),
    );
    vm.register_native(
        "null?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_nil())),
    );
    vm.register_native(
        "pair?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_pair())),
    );
    vm.register_native(
        "list?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let mut slow = args[0];
            let mut fast = args[0];
            loop {
                if fast.is_nil() {
                    return Ok(Value::TRUE);
                }
                if !fast.is_pair() {
                    return Ok(Value::FALSE);
                }
                fast = vm.heap.pair_cdr(fast);
                if fast.is_nil() {
                    return Ok(Value::TRUE);
                }
                if !fast.is_pair() {
                    return Ok(Value::FALSE);
                }
                fast = vm.heap.pair_cdr(fast);
                if slow.is_pair() {
                    slow = vm.heap.pair_cdr(slow);
                }
                if fast.raw_bits == slow.raw_bits {
                    return Ok(Value::FALSE);
                }
            }
        },
    );
    vm.register_native(
        "number?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_number())),
    );
    vm.register_native(
        "real?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_number())),
    );
    vm.register_native(
        "integer?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| {
            if args[0].is_exact_integer() {
                return Ok(Value::TRUE);
            }
            if let Some(f) = args[0].as_float() {
                return Ok(Value::from_bool(f.is_finite() && f.trunc() == f));
            }
            Ok(Value::FALSE)
        },
    );
    vm.register_native(
        "exact?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_exact())),
    );
    vm.register_native(
        "inexact?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_float())),
    );
    vm.register_native(
        "symbol?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_symbol())),
    );
    vm.register_native(
        "string?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_string())),
    );
    vm.register_native(
        "char?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_char())),
    );
    vm.register_native(
        "vector?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_vector())),
    );
    vm.register_native(
        "bytevector?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_bytevector())),
    );
    vm.register_native(
        "hash?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_hash_map())),
    );
    vm.register_native(
        "box?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_box())),
    );
    vm.register_native(
        "procedure?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_callable())),
    );
    vm.register_native(
        "port?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_port())),
    );
    vm.register_native(
        "eof-object?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_eof())),
    );
    vm.register_native(
        "eof-object",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |_, _| Ok(Value::EOF),
    );
    vm.register_native(
        "void?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_void())),
    );
    vm.register_native(
        "void",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "promise?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_promise())),
    );
    vm.register_native(
        "parameter?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_parameter())),
    );
}

fn install_structs(vm: &mut VM) {
    vm.register_native(
        "struct?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |_, args| Ok(Value::from_bool(args[0].is_struct_instance())),
    );

    vm.register_native(
        "%make-struct-type",
        NativeArity::Exact(4),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let name_id = vm.expect_symbol_id(args[0], "struct")?;
            let name = vm.interner.name(name_id).to_string();
            let field_vals = vm.list_to_vec(args[1], "struct")?;
            let field_names: Vec<String> = field_vals
                .into_iter()
                .map(|v| {
                    if let Some(id) = v.as_symbol_id() {
                        vm.interner.name(id).to_string()
                    } else {
                        vm.format_value(v, false)
                    }
                })
                .collect();
            let type_id = vm.next_struct_type_id;
            vm.next_struct_type_id += 1;
            let is_transparent = args[2].is_truthy();
            let is_mutable = args[3].is_truthy();
            vm.alloc_heap_object(HeapObject::StructType(Box::new(StructTypeObject {
                type_id,
                name,
                field_names,
                is_transparent,
                is_mutable,
            })))
        },
    );

    vm.register_native(
        "%make-struct-constructor",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let type_val = args[0];
            let (name, expected_fields, type_id) = {
                let st = vm.heap.as_struct_type(type_val).ok_or_else(|| {
                    SchemeError::type_err(
                        "struct-type",
                        vm.type_name(type_val),
                        Some("struct"),
                        vm.current_span(),
                    )
                })?;
                (st.name.clone(), st.field_names.len(), st.type_id)
            };
            let obj = HeapObject::NativeFunction(Box::new(NativeFunctionObject {
                name,
                arity: NativeArity::Exact(expected_fields),
                docstring: None,
                control_kind: ControlPrimitiveKind::None,
                func: Arc::new(move |vm, ctor_args| {
                    let fields = ctor_args.to_vec();
                    vm.alloc_heap_object(HeapObject::StructInstance(Box::new(
                        StructInstanceObject {
                            struct_type: type_val,
                            type_id,
                            fields,
                        },
                    )))
                }),
            }));
            vm.heap.push_temp_root(type_val);
            let res = vm.heap.allocate(obj);
            vm.heap.pop_temp_root();
            res
        },
    );

    vm.register_native(
        "%make-struct-predicate",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let (name, target_id) = {
                let st = vm.heap.as_struct_type(args[0]).ok_or_else(|| {
                    SchemeError::type_err(
                        "struct-type",
                        vm.type_name(args[0]),
                        Some("struct"),
                        vm.current_span(),
                    )
                })?;
                (format!("{}?", st.name), st.type_id)
            };
            vm.heap
                .allocate(HeapObject::NativeFunction(Box::new(NativeFunctionObject {
                    name,
                    arity: NativeArity::Exact(1),
                    docstring: None,
                    control_kind: ControlPrimitiveKind::None,
                    func: Arc::new(move |vm, p_args| {
                        Ok(Value::from_bool(
                            vm.heap
                                .as_struct_instance(p_args[0])
                                .is_some_and(|inst| inst.type_id == target_id),
                        ))
                    }),
                })))
        },
    );

    vm.register_native(
        "%make-struct-accessor",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let field_idx = vm.expect_non_negative_int(args[1], "struct accessor")?;
            let (target_id, type_name, acc_name) = {
                let st = vm
                    .heap
                    .as_struct_type(args[0])
                    .ok_or_else(|| vm.runtime_error("Invalid struct accessor specification"))?;
                let fname = st
                    .field_names
                    .get(field_idx)
                    .cloned()
                    .unwrap_or_else(|| field_idx.to_string());
                (st.type_id, st.name.clone(), format!("{}-{fname}", st.name))
            };
            let acc_name_clone = acc_name.clone();
            vm.heap
                .allocate(HeapObject::NativeFunction(Box::new(NativeFunctionObject {
                    name: acc_name,
                    arity: NativeArity::Exact(1),
                    docstring: None,
                    control_kind: ControlPrimitiveKind::None,
                    func: Arc::new(move |vm, a_args| {
                        let Some(inst) = vm.heap.as_struct_instance(a_args[0]) else {
                            return Err(SchemeError::type_err(
                                type_name.clone(),
                                vm.type_name(a_args[0]),
                                Some(acc_name_clone.clone()),
                                vm.current_span(),
                            ));
                        };
                        if inst.type_id != target_id {
                            return Err(SchemeError::type_err(
                                type_name.clone(),
                                vm.type_name(a_args[0]),
                                Some(acc_name_clone.clone()),
                                vm.current_span(),
                            ));
                        }
                        Ok(inst.fields[field_idx])
                    }),
                })))
        },
    );

    vm.register_native(
        "%make-struct-mutator",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let field_idx = vm.expect_non_negative_int(args[1], "struct mutator")?;
            let (target_id, type_name, mut_name) = {
                let st = vm
                    .heap
                    .as_struct_type(args[0])
                    .ok_or_else(|| vm.runtime_error("Invalid struct mutator specification"))?;
                let fname = st
                    .field_names
                    .get(field_idx)
                    .cloned()
                    .unwrap_or_else(|| field_idx.to_string());
                (
                    st.type_id,
                    st.name.clone(),
                    format!("set-{}-{fname}!", st.name),
                )
            };
            let mut_name_clone = mut_name.clone();
            vm.heap
                .allocate(HeapObject::NativeFunction(Box::new(NativeFunctionObject {
                    name: mut_name,
                    arity: NativeArity::Exact(2),
                    docstring: None,
                    control_kind: ControlPrimitiveKind::None,
                    func: Arc::new(move |vm, m_args| {
                        let actual_type = vm.type_name(m_args[0]);
                        let span = vm.current_span();
                        let Some(inst) = vm.heap.as_struct_instance_mut(m_args[0]) else {
                            return Err(SchemeError::type_err(
                                type_name.clone(),
                                actual_type,
                                Some(mut_name_clone.clone()),
                                span,
                            ));
                        };
                        if inst.type_id != target_id {
                            return Err(SchemeError::type_err(
                                type_name.clone(),
                                actual_type,
                                Some(mut_name_clone.clone()),
                                span,
                            ));
                        }
                        inst.fields[field_idx] = m_args[1];
                        Ok(Value::VOID)
                    }),
                })))
        },
    );

    vm.register_native(
        "%struct-ref",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let idx = vm.expect_non_negative_int(args[1], "%struct-ref")?;
            let Some(inst) = vm.heap.as_struct_instance(args[0]) else {
                return Err(vm.runtime_error("%struct-ref: invalid struct or field index"));
            };
            inst.fields
                .get(idx)
                .copied()
                .ok_or_else(|| vm.runtime_error("%struct-ref: invalid struct or field index"))
        },
    );

    vm.register_native(
        "%struct-arity",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(inst) = vm.heap.as_struct_instance(args[0]) {
                Ok(Value::from_fixnum_unchecked(inst.fields.len() as i64))
            } else {
                Ok(Value::from_fixnum_unchecked(-1))
            }
        },
    );
}

fn install_continuations_and_exceptions(vm: &mut VM) {
    vm.register_native(
        "apply",
        NativeArity::AtLeast(2),
        ControlPrimitiveKind::Apply,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "call/cc",
        NativeArity::Exact(1),
        ControlPrimitiveKind::CallCC,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "call-with-current-continuation",
        NativeArity::Exact(1),
        ControlPrimitiveKind::CallCC,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "call-with-continuation-prompt",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::CallWithPrompt,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "%shift-to-prompt",
        NativeArity::Exact(2),
        ControlPrimitiveKind::ShiftToPrompt,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "raise-continuable",
        NativeArity::Exact(1),
        ControlPrimitiveKind::RaiseContinuable,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "%raise-continuable",
        NativeArity::Exact(1),
        ControlPrimitiveKind::RaiseContinuable,
        None,
        |_, _| Ok(Value::VOID),
    );
    vm.register_native(
        "%apply-values",
        NativeArity::Exact(2),
        ControlPrimitiveKind::CallWithValues,
        None,
        |_, _| Ok(Value::VOID),
    );

    vm.register_native(
        "values",
        NativeArity::AtLeast(0),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.len() == 1 {
                return Ok(args[0]);
            }
            vm.alloc_with_gc(|h| h.allocate(HeapObject::MultiValues(args.to_vec())))
        },
    );

    let tag = vm.default_prompt_tag;
    vm.define_global("%default-prompt-tag", tag);

    vm.register_native(
        "make-prompt-tag",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let name = if args.is_empty() {
                "prompt".to_string()
            } else {
                vm.format_value(args[0], false)
            };
            vm.alloc_with_gc(|h| {
                h.allocate(HeapObject::PromptTag(PromptTagObject {
                    name: name.clone(),
                }))
            })
        },
    );
    vm.register_native(
        "%push-winder!",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let id = vm.next_winder_id;
            vm.next_winder_id += 1;
            vm.winders.push(Winder {
                id,
                before: args[0],
                after: args[1],
            });
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "%pop-winder!",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.winders.pop();
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "%push-exception-handler!",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            vm.exception_handlers.push(args[0]);
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "%pop-exception-handler!",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.exception_handlers.pop();
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "error",
        NativeArity::AtLeast(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let msg = vm.format_value(args[0], false);
            if args.len() == 1 {
                Err(vm.runtime_error(msg))
            } else {
                let irritants: Vec<String> = args[1..]
                    .iter()
                    .map(|&v| vm.format_value(v, true))
                    .collect();
                let sep = if msg.ends_with(':') { " " } else { ": " };
                Err(vm.runtime_error(format!("{msg}{sep}{}", irritants.join(" "))))
            }
        },
    );
    vm.register_native(
        "error-object?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.heap
                    .as_custom(args[0])
                    .is_some_and(|c| c.is::<SchemeErrorObject>()),
            ))
        },
    );
    vm.register_native(
        "error-object-message",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let msg = vm
                .heap
                .as_custom(args[0])
                .and_then(|c| c.downcast_ref::<SchemeErrorObject>())
                .map(|e| e.message.clone())
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "error-object",
                        vm.type_name(args[0]),
                        Some("error-object-message"),
                        vm.current_span(),
                    )
                })?;
            vm.alloc_string(msg)
        },
    );
    vm.register_native(
        "%with-handler",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let handler = args[0];
            let thunk = args[1];
            vm.heap.push_temp_root(handler);
            let res = vm.call_function(thunk, &[]);
            match res {
                Ok(val) => {
                    vm.heap.pop_temp_root();
                    Ok(val)
                }
                Err(
                    e @ (SchemeError::Cancelled
                    | SchemeError::FuelExhausted { .. }
                    | SchemeError::MemoryLimitExceeded { .. }),
                ) => {
                    vm.heap.pop_temp_root();
                    Err(e)
                }
                Err(err) => {
                    let err_val = if matches!(err, SchemeError::RaisedValue { .. })
                        && let Some(raised) = vm.last_raised_value.take()
                    {
                        raised
                    } else {
                        vm.last_raised_value = None;
                        let msg = match &err {
                            SchemeError::RuntimeError { message, .. } => message.clone(),
                            other => other.headline(),
                        };
                        let obj = UserDataBox::new(SchemeErrorObject { message: msg });
                        match vm.alloc_heap_object(HeapObject::CustomObject(obj)) {
                            Ok(v) => v,
                            Err(alloc_err) => {
                                vm.heap.pop_temp_root();
                                return Err(alloc_err);
                            }
                        }
                    };
                    vm.heap.push_temp_root(err_val);
                    let handled = vm.call_function(handler, &[err_val]);
                    vm.heap.pop_temp_root();
                    vm.heap.pop_temp_root();
                    handled
                }
            }
        },
    );
    vm.register_native(
        "eval-string",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let src = vm.expect_str(args[0], "eval-string")?.to_string();
            vm.eval_nested(&src, "<eval-string>")
        },
    );
    vm.register_native(
        "eval",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let datum = value_to_datum(vm, args[0], 0)?;
            vm.eval_datum_nested(datum, "<eval>")
        },
    );
    vm.register_native(
        "load",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_str(args[0], "load")?.to_string();
            vm.require_file_read(&path, "load")?;
            let canon = FilesystemPolicy::canonicalize_path(&path);
            let src = std::fs::read_to_string(&canon)
                .map_err(|e| vm.runtime_error(format!("load '{path}': {e}")))?;
            vm.eval_nested(&src, &path)
        },
    );

    vm.register_native(
        "%make-promise",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let thunk = args[0];
            vm.heap.push_temp_root(thunk);
            let res = vm.alloc_with_gc(|h| {
                h.allocate(HeapObject::Promise(PromiseObject {
                    thunk,
                    forced_value: None,
                }))
            });
            vm.heap.pop_temp_root();
            res
        },
    );
    vm.register_native(
        "force",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some((thunk, cached)) = vm
                .heap
                .as_promise(args[0])
                .map(|p| (p.thunk, p.forced_value))
            else {
                return Ok(args[0]);
            };
            if let Some(v) = cached {
                return Ok(v);
            }
            let result = vm.call_function(thunk, &[])?;
            if let Some(p) = vm.heap.as_promise_mut(args[0]) {
                p.forced_value = Some(result);
            }
            Ok(result)
        },
    );

    // R7RS Dynamic Parameters
    vm.register_native(
        "make-parameter",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let converter = if args.len() == 2 { Some(args[1]) } else { None };
            let initial = if let Some(conv) = converter {
                vm.call_function(conv, &[args[0]])?
            } else {
                args[0]
            };
            vm.alloc_with_gc(|h| {
                h.allocate(HeapObject::Parameter(ParameterObject {
                    value: initial,
                    converter,
                }))
            })
        },
    );
    vm.register_native(
        "%parameter-convert",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(p) = vm.heap.as_parameter(args[0]) else {
                return Err(SchemeError::type_err(
                    "parameter",
                    vm.type_name(args[0]),
                    Some("parameterize"),
                    vm.current_span(),
                ));
            };
            if let Some(conv) = p.converter {
                vm.call_function(conv, &[args[1]])
            } else {
                Ok(args[1])
            }
        },
    );
    vm.register_native(
        "%parameter-swap!",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let actual = vm.type_name(args[0]);
            let span = vm.current_span();
            let Some(p) = vm.heap.as_parameter_mut(args[0]) else {
                return Err(SchemeError::type_err(
                    "parameter",
                    actual,
                    Some("parameterize"),
                    span,
                ));
            };
            let prev = p.value;
            p.value = args[1];
            Ok(prev)
        },
    );

    // Self-Documentation & Introspection (`C-h f`, jump-to-definition, `apropos`)
    vm.register_native(
        "procedure-doc",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let doc = vm
                .heap
                .as_closure(args[0])
                .and_then(|cl| cl.prototype.docstring.clone())
                .or_else(|| {
                    vm.heap
                        .as_native_function(args[0])
                        .and_then(|nf| nf.docstring.clone())
                });
            match doc {
                Some(d) => vm.alloc_string(d),
                None => Ok(Value::FALSE),
            }
        },
    );
    vm.register_native(
        "procedure-name",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let name = vm
                .heap
                .as_closure(args[0])
                .map(|cl| cl.prototype.name.clone())
                .or_else(|| {
                    vm.heap
                        .as_native_function(args[0])
                        .map(|nf| nf.name.clone())
                });
            match name {
                Some(n) => vm.alloc_string(n),
                None => Ok(Value::FALSE),
            }
        },
    );
    vm.register_native(
        "procedure-source",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(span) = vm
                .heap
                .as_closure(args[0])
                .and_then(|cl| cl.prototype.definition_span.clone())
            else {
                return Ok(Value::FALSE);
            };
            vm.heap.disable_gc();
            let res = (|| {
                let mut entries = HashMap::new();
                let k_file = vm.interner.symbol_value("file");
                let k_line = vm.interner.symbol_value("line");
                let k_col = vm.interner.symbol_value("column");
                let v_file = vm.heap.make_string(span.source_name)?;
                entries.insert(vm.heap.hash_key(k_file), (k_file, v_file));
                entries.insert(
                    vm.heap.hash_key(k_line),
                    (k_line, Value::from_fixnum_unchecked(span.start.line as i64)),
                );
                entries.insert(
                    vm.heap.hash_key(k_col),
                    (
                        k_col,
                        Value::from_fixnum_unchecked(span.start.column as i64),
                    ),
                );
                vm.heap
                    .allocate(HeapObject::HashMap(Box::new(HashMapObject { entries })))
            })();
            vm.heap.enable_gc();
            res
        },
    );
    vm.register_native(
        "procedure-arity",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(cl) = vm.heap.as_closure(args[0]) {
                let arity = cl.prototype.arity as i64;
                let is_var = cl.prototype.is_variadic;
                return if is_var {
                    vm.alloc_with_gc(|h| {
                        h.make_pair(Value::from_fixnum_unchecked(arity), Value::FALSE)
                    })
                } else {
                    Ok(Value::from_fixnum_unchecked(arity))
                };
            }
            if let Some(nf) = vm.heap.as_native_function(args[0]) {
                return match nf.arity {
                    NativeArity::Exact(n) => Ok(Value::from_fixnum_unchecked(n as i64)),
                    NativeArity::AtLeast(min) => vm.alloc_with_gc(|h| {
                        h.make_pair(Value::from_fixnum_unchecked(min as i64), Value::FALSE)
                    }),
                    NativeArity::Range(min, max) => vm.alloc_with_gc(|h| {
                        h.make_pair(
                            Value::from_fixnum_unchecked(min as i64),
                            Value::from_fixnum_unchecked(max as i64),
                        )
                    }),
                };
            }
            Err(SchemeError::type_err(
                "procedure",
                vm.type_name(args[0]),
                Some("procedure-arity"),
                vm.current_span(),
            ))
        },
    );
    vm.register_native(
        "apropos",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let query = vm.expect_string(args[0], "apropos")?.to_lowercase();
            let matches: Vec<String> = vm
                .defined_global_names()
                .into_iter()
                .filter(|n| n.to_lowercase().contains(&query))
                .collect();
            let syms: Vec<Value> = matches
                .iter()
                .map(|n| vm.interner.symbol_value(n))
                .collect();
            vm.alloc_with_gc(|h| h.make_list(&syms))
        },
    );
}
