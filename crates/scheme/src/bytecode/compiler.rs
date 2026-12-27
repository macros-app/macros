use std::collections::HashSet;
use std::sync::Arc;

use crate::frontend::datum::{Datum, DatumKind, SyntaxSymbol};
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};
use crate::value::heap_objects::HeapObject;
use crate::value::{Heap, SymbolInterner, Value};

use super::chunk::{CaptureDescriptor, Chunk, Prototype};
use super::opcode::OpCode;

#[derive(Debug, Clone)]
struct Local {
    name: String,
    slot: u16,
    is_boxed: bool,
}

struct FunctionContext {
    name: String,
    arity: usize,
    is_variadic: bool,
    self_binding_name: Option<String>,
    global_self_symbol_id: Option<u32>,
    chunk: Chunk,
    locals: Vec<Local>,
    captures: Vec<(String, CaptureDescriptor)>,
    stack_depth: usize,
}

impl FunctionContext {
    fn new(
        name: String,
        arity: usize,
        is_variadic: bool,
        self_binding_name: Option<String>,
        global_self_symbol_id: Option<u32>,
    ) -> Self {
        Self {
            name,
            arity,
            is_variadic,
            self_binding_name,
            global_self_symbol_id,
            chunk: Chunk::new(),
            locals: Vec::new(),
            captures: Vec::new(),
            stack_depth: 0,
        }
    }

    fn resolve_local(&self, name: &str) -> Option<Local> {
        self.locals.iter().rev().find(|l| l.name == name).cloned()
    }
}

const MAX_COMPILE_DEPTH: usize = 128;
const MAX_DATUM_VALUE_DEPTH: usize = 256;

/// Compiles macro-expanded Scheme datums into bytecode `Prototype`s.
pub struct Compiler<'a> {
    heap: &'a mut Heap,
    interner: &'a mut SymbolInterner,
    next_prototype_id: &'a mut u32,
    scopes: Vec<FunctionContext>,
    compile_depth: usize,
}

impl<'a> Compiler<'a> {
    fn alloc_prototype_id(&mut self) -> u32 {
        let id = *self.next_prototype_id;
        *self.next_prototype_id = id.wrapping_add(1);
        id
    }

    pub fn compile_top_level(
        heap: &'a mut Heap,
        interner: &'a mut SymbolInterner,
        next_prototype_id: &'a mut u32,
        forms: &[Datum],
        name: &str,
    ) -> SchemeResult<Arc<Prototype>> {
        let mut compiler = Self {
            heap,
            interner,
            next_prototype_id,
            scopes: vec![FunctionContext::new(name.to_string(), 0, false, None, None)],
            compile_depth: 0,
        };

        if forms.is_empty() {
            let syn = SourceSpan::synthetic();
            compiler.cur_mut().chunk.emit(OpCode::LoadVoid, 0, &syn);
            compiler.cur_mut().chunk.emit(OpCode::ReturnVal, 0, &syn);
        } else {
            for (i, form) in forms.iter().enumerate() {
                let is_last = i + 1 == forms.len();
                compiler.compile_expr(form, is_last)?;
                if !is_last {
                    compiler.cur_mut().chunk.emit(OpCode::Pop, 0, &form.span);
                }
            }
            let last_span = forms
                .last()
                .map(|f| f.span.clone())
                .unwrap_or_else(SourceSpan::synthetic);
            compiler
                .cur_mut()
                .chunk
                .emit(OpCode::ReturnVal, 0, &last_span);
        }

        let ctx = compiler.scopes.pop().unwrap();
        let proto_id = compiler.alloc_prototype_id();
        Ok(Arc::new(Prototype::new(
            proto_id,
            ctx.name,
            0,
            false,
            ctx.chunk,
            Vec::new(),
            None,
            None,
            None,
        )))
    }

    pub fn datum_to_value(
        heap: &mut Heap,
        interner: &mut SymbolInterner,
        datum: &Datum,
    ) -> SchemeResult<Value> {
        heap.disable_gc();
        let res = Self::datum_to_value_inner(heap, interner, datum, 0);
        heap.enable_gc();
        res
    }

    fn datum_to_value_inner(
        heap: &mut Heap,
        interner: &mut SymbolInterner,
        datum: &Datum,
        depth: usize,
    ) -> SchemeResult<Value> {
        if depth >= MAX_DATUM_VALUE_DEPTH {
            return Err(SchemeError::compile(
                "Maximum quoted datum nesting depth exceeded",
                datum.span.clone(),
            ));
        }
        match &datum.kind {
            DatumKind::Bool(b) => Ok(Value::from_bool(*b)),
            DatumKind::Int(i) => heap.make_int(*i),
            DatumKind::BigInt(b) => heap.make_bigint(b.clone()),
            DatumKind::Rational(n, d) => heap.make_rational_parts(n.clone(), d.clone()),
            DatumKind::Float(f) => Ok(Value::from_float(*f)),
            DatumKind::Char(c) => Ok(Value::from_char(*c)),
            DatumKind::String(s) => heap.make_string(s.clone()),
            DatumKind::Symbol(s) => Ok(interner.symbol_value(&s.name)),
            DatumKind::Keyword(k) => Ok(interner.symbol_value(&format!("#:{k}"))),
            DatumKind::List(items) => {
                let mut cur = Value::NIL;
                for item in items.iter().rev() {
                    let v = Self::datum_to_value_inner(heap, interner, item, depth + 1)?;
                    cur = heap.make_pair(v, cur)?;
                }
                Ok(cur)
            }
            DatumKind::DottedList(head, tail) => {
                let mut cur = Self::datum_to_value_inner(heap, interner, tail, depth + 1)?;
                for item in head.iter().rev() {
                    let v = Self::datum_to_value_inner(heap, interner, item, depth + 1)?;
                    cur = heap.make_pair(v, cur)?;
                }
                Ok(cur)
            }
            DatumKind::Vector(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(Self::datum_to_value_inner(heap, interner, item, depth + 1)?);
                }
                heap.allocate(HeapObject::Vector(vals))
            }
            DatumKind::Bytevector(bytes) => heap.allocate(HeapObject::Bytevector(bytes.clone())),
        }
    }

    #[inline]
    fn cur(&self) -> &FunctionContext {
        self.scopes.last().unwrap()
    }

    #[inline]
    fn cur_mut(&mut self) -> &mut FunctionContext {
        self.scopes.last_mut().unwrap()
    }

    fn is_lexically_bound(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .rev()
            .any(|s| s.resolve_local(name).is_some())
    }

    fn resolve_capture_at(&mut self, scope_idx: usize, name: &str) -> Option<(u16, bool)> {
        if let Some((idx, (_, desc))) = self.scopes[scope_idx]
            .captures
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n == name)
        {
            return Some((idx as u16, desc.is_boxed));
        }
        if scope_idx == 0 {
            return None;
        }
        let parent_idx = scope_idx - 1;
        if let Some(local) = self.scopes[parent_idx].resolve_local(name) {
            let desc = CaptureDescriptor {
                is_local: true,
                index: local.slot,
                is_boxed: local.is_boxed,
            };
            let idx = self.scopes[scope_idx].captures.len() as u16;
            self.scopes[scope_idx]
                .captures
                .push((name.to_string(), desc));
            return Some((idx, local.is_boxed));
        }
        if let Some((parent_cap_idx, is_boxed)) = self.resolve_capture_at(parent_idx, name) {
            let desc = CaptureDescriptor {
                is_local: false,
                index: parent_cap_idx,
                is_boxed,
            };
            let idx = self.scopes[scope_idx].captures.len() as u16;
            self.scopes[scope_idx]
                .captures
                .push((name.to_string(), desc));
            return Some((idx, is_boxed));
        }
        None
    }

    fn resolve_capture(&mut self, name: &str) -> Option<(u16, bool)> {
        let top = self.scopes.len() - 1;
        self.resolve_capture_at(top, name)
    }

    fn compile_expr(&mut self, datum: &Datum, tail_position: bool) -> SchemeResult<()> {
        if self.compile_depth >= MAX_COMPILE_DEPTH {
            return Err(SchemeError::compile(
                "Maximum expression nesting depth exceeded",
                datum.span.clone(),
            ));
        }
        self.compile_depth += 1;
        let res = self.compile_expr_inner(datum, tail_position);
        self.compile_depth -= 1;
        res
    }

    fn compile_expr_inner(&mut self, datum: &Datum, tail_position: bool) -> SchemeResult<()> {
        match &datum.kind {
            DatumKind::Bool(b) => {
                let op = if *b {
                    OpCode::LoadTrue
                } else {
                    OpCode::LoadFalse
                };
                self.cur_mut().chunk.emit(op, 0, &datum.span);
            }
            DatumKind::Int(n) => {
                if *n >= -(1i64 << 23) && *n < (1i64 << 23) {
                    self.cur_mut()
                        .chunk
                        .emit_signed(OpCode::LoadSmallInt, *n as i32, &datum.span);
                } else {
                    let val = self.heap.make_int(*n)?;
                    let idx = self.cur_mut().chunk.add_constant(val);
                    self.cur_mut()
                        .chunk
                        .emit(OpCode::LoadConst, idx, &datum.span);
                }
            }
            DatumKind::BigInt(b) => {
                let val = self.heap.make_bigint(b.clone())?;
                let idx = self.cur_mut().chunk.add_constant(val);
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::Rational(n, d) => {
                let val = self.heap.make_rational_parts(n.clone(), d.clone())?;
                let idx = self.cur_mut().chunk.add_constant(val);
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::Float(f) => {
                let idx = self.cur_mut().chunk.add_constant(Value::from_float(*f));
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::Char(c) => {
                let idx = self.cur_mut().chunk.add_constant(Value::from_char(*c));
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::String(s) => {
                let val = self.heap.make_string(s.clone())?;
                let idx = self.cur_mut().chunk.add_constant(val);
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::Keyword(k) => {
                let val = self.interner.symbol_value(&format!("#:{k}"));
                let idx = self.cur_mut().chunk.add_constant(val);
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::Vector(_) | DatumKind::Bytevector(_) => {
                let val = Self::datum_to_value(self.heap, self.interner, datum)?;
                let idx = self.cur_mut().chunk.add_constant(val);
                self.cur_mut()
                    .chunk
                    .emit(OpCode::LoadConst, idx, &datum.span);
            }
            DatumKind::Symbol(sym) => {
                self.compile_variable_read(sym, &datum.span);
            }
            DatumKind::DottedList(_, _) => {
                return Err(SchemeError::compile(
                    "Cannot evaluate an unquoted dotted list",
                    datum.span.clone(),
                ));
            }
            DatumKind::List(items) => {
                let Some(head) = items.first() else {
                    self.cur_mut().chunk.emit(OpCode::LoadNil, 0, &datum.span);
                    return Ok(());
                };

                if let Some(head_sym) = head.symbol_value()
                    && !self.is_lexically_bound(&head_sym.mangled_name())
                {
                    match head_sym.name.as_str() {
                        "quote" => {
                            if items.len() != 2 {
                                return Err(SchemeError::compile(
                                    "quote expects 1 argument",
                                    datum.span.clone(),
                                ));
                            }
                            return self.compile_quote(&items[1], &datum.span);
                        }
                        "if" => return self.compile_if(items, tail_position, &datum.span),
                        "begin" => {
                            return self.compile_begin(&items[1..], tail_position, &datum.span);
                        }
                        "define" => return self.compile_define(items, &datum.span),
                        "set!" => return self.compile_set(items, &datum.span),
                        "lambda" => {
                            return self.compile_lambda(items, None, None, None, &datum.span);
                        }
                        "let" => return self.compile_let(items, tail_position, &datum.span),
                        "letrec" => return self.compile_letrec(items, tail_position, &datum.span),
                        "provide" => return self.compile_provide(&items[1..], &datum.span),
                        "require" => return self.compile_require(&items[1..], &datum.span),
                        other => {
                            if self.try_compile_fast_primitive(other, &items[1..], &datum.span)? {
                                return Ok(());
                            }
                        }
                    }
                }

                // Direct self-recursion fast path for immutable `letrec` / `named let` loops
                let args = &items[1..];
                if let Some(head_sym) = head.symbol_value() {
                    let mangled = head_sym.mangled_name();
                    let is_self = self.cur().self_binding_name.as_deref() == Some(mangled.as_str())
                        && self.cur().resolve_local(&mangled).is_none()
                        && !self.cur().is_variadic
                        && args.len() == self.cur().arity;
                    if is_self {
                        let saved_depth = self.cur().stack_depth;
                        for arg in args {
                            self.compile_expr(arg, false)?;
                            self.cur_mut().stack_depth += 1;
                        }
                        self.cur_mut().stack_depth = saved_depth;
                        let op = if tail_position {
                            OpCode::SelfTailCall
                        } else {
                            OpCode::SelfCall
                        };
                        self.cur_mut()
                            .chunk
                            .emit(op, args.len() as u32, &datum.span);
                        return Ok(());
                    }
                }

                self.compile_call(head, args, tail_position, &datum.span)?;
            }
        }
        Ok(())
    }

    fn compile_variable_read(&mut self, sym: &SyntaxSymbol, span: &SourceSpan) {
        let mangled = sym.mangled_name();
        if let Some(local) = self.cur().resolve_local(&mangled) {
            let op = if local.is_boxed {
                OpCode::GetLocalBoxed
            } else {
                OpCode::GetLocal
            };
            self.cur_mut().chunk.emit(op, local.slot as u32, span);
            return;
        }
        if let Some((idx, is_boxed)) = self.resolve_capture(&mangled) {
            let op = if is_boxed {
                OpCode::GetCaptureBoxed
            } else {
                OpCode::GetCapture
            };
            self.cur_mut().chunk.emit(op, idx as u32, span);
            return;
        }
        let global_id = self.interner.intern(&sym.name);
        self.cur_mut()
            .chunk
            .emit(OpCode::GetGlobal, global_id, span);
    }

    fn compile_set(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<()> {
        if items.len() != 3 {
            return Err(SchemeError::compile("Malformed set!", span.clone()));
        }
        let Some(sym) = items[1].symbol_value() else {
            return Err(SchemeError::compile("Malformed set!", span.clone()));
        };
        self.compile_expr(&items[2], false)?;

        let mangled = sym.mangled_name();
        if let Some(local) = self.cur().resolve_local(&mangled) {
            let op = if local.is_boxed {
                OpCode::SetLocalBoxed
            } else {
                OpCode::SetLocal
            };
            self.cur_mut().chunk.emit(op, local.slot as u32, span);
        } else if let Some((idx, _)) = self.resolve_capture(&mangled) {
            self.cur_mut()
                .chunk
                .emit(OpCode::SetCaptureBoxed, idx as u32, span);
        } else {
            let global_id = self.interner.intern(&sym.name);
            self.cur_mut()
                .chunk
                .emit(OpCode::SetGlobal, global_id, span);
        }
        self.cur_mut().chunk.emit(OpCode::Pop, 0, span);
        self.cur_mut().chunk.emit(OpCode::LoadVoid, 0, span);
        Ok(())
    }

    fn compile_define(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<()> {
        if items.len() != 3 {
            return Err(SchemeError::compile("Malformed define", span.clone()));
        }
        let Some(sym) = items[1].symbol_value() else {
            return Err(SchemeError::compile("Malformed define", span.clone()));
        };
        let global_id = self.interner.intern(&sym.name);
        if let DatumKind::List(rhs_items) = &items[2].kind
            && rhs_items.first().and_then(Datum::symbol_name) == Some("lambda")
        {
            self.compile_lambda(
                rhs_items,
                Some(sym.name.clone()),
                None,
                Some(global_id),
                &items[2].span,
            )?;
        } else {
            self.compile_expr(&items[2], false)?;
        }
        self.cur_mut()
            .chunk
            .emit(OpCode::DefineGlobal, global_id, span);
        self.cur_mut().chunk.emit(OpCode::LoadVoid, 0, span);
        Ok(())
    }

    fn compile_if(
        &mut self,
        items: &[Datum],
        tail_position: bool,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        if items.len() != 3 && items.len() != 4 {
            return Err(SchemeError::compile(
                "if expects 2 or 3 subexpressions",
                span.clone(),
            ));
        }
        self.compile_expr(&items[1], false)?;
        let jump_to_else = self.cur_mut().chunk.emit_jump(OpCode::JumpIfFalse, span);

        self.compile_expr(&items[2], tail_position)?;
        let jump_over_else = self.cur_mut().chunk.emit_jump(OpCode::Jump, span);

        self.cur_mut().chunk.patch_jump(jump_to_else);
        if items.len() == 4 {
            self.compile_expr(&items[3], tail_position)?;
        } else {
            self.cur_mut().chunk.emit(OpCode::LoadVoid, 0, span);
        }
        self.cur_mut().chunk.patch_jump(jump_over_else);
        Ok(())
    }

    fn compile_begin(
        &mut self,
        exprs: &[Datum],
        tail_position: bool,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        if exprs.is_empty() {
            self.cur_mut().chunk.emit(OpCode::LoadVoid, 0, span);
            return Ok(());
        }
        for (i, expr) in exprs.iter().enumerate() {
            let is_last = i + 1 == exprs.len();
            self.compile_expr(expr, is_last && tail_position)?;
            if !is_last {
                self.cur_mut().chunk.emit(OpCode::Pop, 0, &expr.span);
            }
        }
        Ok(())
    }

    fn compile_lambda(
        &mut self,
        items: &[Datum],
        name_hint: Option<String>,
        self_binding_name: Option<String>,
        global_self_id: Option<u32>,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        if items.len() < 3 {
            return Err(SchemeError::compile("Malformed lambda", span.clone()));
        }
        let (param_syms, is_variadic) = Self::parse_formals(&items[1])?;
        let mut body_slice = &items[2..];
        let mut docstring = None;
        if body_slice.len() >= 2
            && let DatumKind::String(doc) = &body_slice[0].kind
        {
            docstring = Some(doc.clone());
            body_slice = &body_slice[1..];
        }
        let fixed_arity = if is_variadic {
            param_syms.len() - 1
        } else {
            param_syms.len()
        };
        let mutated = Self::collect_mutated_vars(body_slice);
        let fn_name = name_hint.unwrap_or_else(|| format!("<lambda:{}>", span.start.line));

        let mut fn_ctx = FunctionContext::new(
            fn_name,
            fixed_arity,
            is_variadic,
            self_binding_name,
            global_self_id,
        );
        for (idx, sym) in param_syms.iter().enumerate() {
            let mangled = sym.mangled_name();
            let is_boxed = mutated.contains(&mangled);
            fn_ctx.locals.push(Local {
                name: mangled,
                slot: idx as u16,
                is_boxed,
            });
            if is_boxed {
                fn_ctx.chunk.emit(OpCode::BoxLocal, idx as u32, span);
            }
        }
        fn_ctx.stack_depth = param_syms.len();

        self.scopes.push(fn_ctx);
        self.compile_begin(body_slice, true, span)?;
        self.cur_mut().chunk.emit(OpCode::ReturnVal, 0, span);
        let finished = self.scopes.pop().unwrap();

        let proto_id = self.alloc_prototype_id();
        let proto = Arc::new(Prototype::new(
            proto_id,
            finished.name,
            finished.arity,
            finished.is_variadic,
            finished.chunk,
            finished.captures.into_iter().map(|(_, d)| d).collect(),
            finished.global_self_symbol_id,
            docstring,
            span.is_valid().then(|| span.clone()),
        ));
        let proto_idx = self.cur_mut().chunk.add_prototype(proto);
        self.cur_mut()
            .chunk
            .emit(OpCode::MakeClosure, proto_idx, span);
        Ok(())
    }

    fn compile_let(
        &mut self,
        items: &[Datum],
        tail_position: bool,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        if items.len() < 3 {
            return Err(SchemeError::compile("Malformed let", span.clone()));
        }
        let DatumKind::List(bindings) = &items[1].kind else {
            return Err(SchemeError::compile("Malformed let", span.clone()));
        };
        let body = &items[2..];
        let mutated = Self::collect_mutated_vars(body);

        let saved_local_count = self.cur().locals.len();
        let saved_depth = self.cur().stack_depth;
        let mut new_locals = Vec::with_capacity(bindings.len());

        for b in bindings {
            let DatumKind::List(pair) = &b.kind else {
                return Err(SchemeError::compile(
                    "Malformed let binding",
                    b.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::compile(
                    "Malformed let binding",
                    b.span.clone(),
                ));
            }
            let Some(sym) = pair[0].symbol_value() else {
                return Err(SchemeError::compile(
                    "Malformed let binding",
                    b.span.clone(),
                ));
            };
            let mangled = sym.mangled_name();
            let is_boxed = mutated.contains(&mangled);

            if let DatumKind::List(rhs) = &pair[1].kind
                && rhs.first().and_then(Datum::symbol_name) == Some("lambda")
            {
                self.compile_lambda(rhs, Some(sym.name.clone()), None, None, &pair[1].span)?;
            } else {
                self.compile_expr(&pair[1], false)?;
            }
            if is_boxed {
                self.cur_mut().chunk.emit(OpCode::MakeBox, 0, &b.span);
            }
            let slot = self.cur().stack_depth as u16;
            self.cur_mut().stack_depth += 1;
            new_locals.push(Local {
                name: mangled,
                slot,
                is_boxed,
            });
        }

        let new_count = new_locals.len();
        self.cur_mut().locals.extend(new_locals);
        self.compile_begin(body, tail_position, span)?;

        if new_count > 0 {
            self.cur_mut()
                .chunk
                .emit(OpCode::PopN, new_count as u32, span);
        }
        self.cur_mut().locals.truncate(saved_local_count);
        self.cur_mut().stack_depth = saved_depth;
        Ok(())
    }

    fn compile_letrec(
        &mut self,
        items: &[Datum],
        tail_position: bool,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        if items.len() < 3 {
            return Err(SchemeError::compile("Malformed letrec", span.clone()));
        }
        let DatumKind::List(bindings) = &items[1].kind else {
            return Err(SchemeError::compile("Malformed letrec", span.clone()));
        };
        let body = &items[2..];
        let saved_local_count = self.cur().locals.len();
        let saved_depth = self.cur().stack_depth;

        let mut all_mutated = Self::collect_mutated_vars(body);
        let mut parsed = Vec::with_capacity(bindings.len());

        for b in bindings {
            let DatumKind::List(pair) = &b.kind else {
                return Err(SchemeError::compile(
                    "Malformed letrec binding",
                    b.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::compile(
                    "Malformed letrec binding",
                    b.span.clone(),
                ));
            }
            let Some(sym) = pair[0].symbol_value() else {
                return Err(SchemeError::compile(
                    "Malformed letrec binding",
                    b.span.clone(),
                ));
            };
            all_mutated.extend(Self::collect_mutated_vars(std::slice::from_ref(&pair[1])));
            self.cur_mut().chunk.emit(OpCode::LoadUndefined, 0, &b.span);
            self.cur_mut().chunk.emit(OpCode::MakeBox, 0, &b.span);
            let slot = self.cur().stack_depth as u16;
            self.cur_mut().stack_depth += 1;
            self.cur_mut().locals.push(Local {
                name: sym.mangled_name(),
                slot,
                is_boxed: true,
            });
            parsed.push((sym.clone(), &pair[1], slot, &b.span));
        }

        for (sym, rhs, slot, bspan) in &parsed {
            if let DatumKind::List(rhs_items) = &rhs.kind
                && rhs_items.first().and_then(Datum::symbol_name) == Some("lambda")
            {
                let mangled = sym.mangled_name();
                let is_immutable_self = !all_mutated.contains(&mangled);
                self.compile_lambda(
                    rhs_items,
                    Some(sym.name.clone()),
                    if is_immutable_self {
                        Some(mangled)
                    } else {
                        None
                    },
                    None,
                    &rhs.span,
                )?;
            } else {
                self.compile_expr(rhs, false)?;
            }
            self.cur_mut()
                .chunk
                .emit(OpCode::SetLocalBoxed, *slot as u32, bspan);
            self.cur_mut().chunk.emit(OpCode::Pop, 0, bspan);
        }

        self.compile_begin(body, tail_position, span)?;

        if !parsed.is_empty() {
            self.cur_mut()
                .chunk
                .emit(OpCode::PopN, parsed.len() as u32, span);
        }
        self.cur_mut().locals.truncate(saved_local_count);
        self.cur_mut().stack_depth = saved_depth;
        Ok(())
    }

    fn parse_formals(datum: &Datum) -> SchemeResult<(Vec<SyntaxSymbol>, bool)> {
        match &datum.kind {
            DatumKind::Symbol(rest) => Ok((vec![rest.clone()], true)),
            DatumKind::List(items) => {
                let syms = items
                    .iter()
                    .map(|item| {
                        item.symbol_value().cloned().ok_or_else(|| {
                            SchemeError::compile(
                                "Formal parameter must be an identifier",
                                item.span.clone(),
                            )
                        })
                    })
                    .collect::<SchemeResult<Vec<_>>>()?;
                Ok((syms, false))
            }
            DatumKind::DottedList(head, tail) => {
                let mut syms = head
                    .iter()
                    .map(|item| {
                        item.symbol_value().cloned().ok_or_else(|| {
                            SchemeError::compile(
                                "Formal parameter must be an identifier",
                                item.span.clone(),
                            )
                        })
                    })
                    .collect::<SchemeResult<Vec<_>>>()?;
                let tail_sym = tail.symbol_value().cloned().ok_or_else(|| {
                    SchemeError::compile("Rest parameter must be an identifier", tail.span.clone())
                })?;
                syms.push(tail_sym);
                Ok((syms, true))
            }
            _ => Err(SchemeError::compile(
                "Invalid lambda formal parameters",
                datum.span.clone(),
            )),
        }
    }

    fn compile_provide(&mut self, syms: &[Datum], span: &SourceSpan) -> SchemeResult<()> {
        let mut names = Vec::with_capacity(syms.len());
        for d in syms {
            if d.symbol_value().is_none() {
                return Err(SchemeError::compile(
                    "provide expects symbol names",
                    d.span.clone(),
                ));
            }
            names.push(Datum::list(
                vec![Datum::symbol("quote", d.span.clone()), d.clone()],
                d.span.clone(),
            ));
        }
        let callee = Datum::symbol("%module-provide", span.clone());
        self.compile_call(&callee, &names, false, span)
    }

    fn compile_require(&mut self, specs: &[Datum], span: &SourceSpan) -> SchemeResult<()> {
        let quoted: Vec<Datum> = specs
            .iter()
            .map(|d| {
                Datum::list(
                    vec![Datum::symbol("quote", d.span.clone()), d.clone()],
                    d.span.clone(),
                )
            })
            .collect();
        let callee = Datum::symbol("%module-require", span.clone());
        self.compile_call(&callee, &quoted, false, span)
    }

    fn compile_call(
        &mut self,
        callee: &Datum,
        args: &[Datum],
        tail_position: bool,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        let saved_depth = self.cur().stack_depth;
        self.compile_expr(callee, false)?;
        self.cur_mut().stack_depth += 1;
        for arg in args {
            self.compile_expr(arg, false)?;
            self.cur_mut().stack_depth += 1;
        }
        self.cur_mut().stack_depth = saved_depth;
        let op = if tail_position {
            OpCode::TailCall
        } else {
            OpCode::Call
        };
        self.cur_mut().chunk.emit(op, args.len() as u32, span);
        Ok(())
    }

    fn try_compile_fast_primitive(
        &mut self,
        name: &str,
        args: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<bool> {
        let saved_depth = self.cur().stack_depth;

        let unary = |this: &mut Self, op: OpCode| -> SchemeResult<bool> {
            if args.len() != 1 {
                return Ok(false);
            }
            this.compile_expr(&args[0], false)?;
            this.cur_mut().chunk.emit(op, 0, span);
            Ok(true)
        };

        let binary = |this: &mut Self, op: OpCode| -> SchemeResult<bool> {
            if args.len() != 2 {
                return Ok(false);
            }
            this.compile_expr(&args[0], false)?;
            this.cur_mut().stack_depth += 1;
            this.compile_expr(&args[1], false)?;
            this.cur_mut().stack_depth = saved_depth;
            this.cur_mut().chunk.emit(op, 0, span);
            Ok(true)
        };

        match name {
            "+" => binary(self, OpCode::Add2),
            "-" => binary(self, OpCode::Sub2),
            "*" => binary(self, OpCode::Mul2),
            "/" => binary(self, OpCode::Div2),
            "<" => binary(self, OpCode::Lt2),
            "<=" => binary(self, OpCode::Le2),
            ">" => binary(self, OpCode::Gt2),
            ">=" => binary(self, OpCode::Ge2),
            "=" => binary(self, OpCode::NumEq2),
            "eq?" => binary(self, OpCode::Eq),
            "not" => unary(self, OpCode::NotOp),
            "null?" => unary(self, OpCode::IsNull),
            "pair?" => unary(self, OpCode::IsPair),
            "cons" => binary(self, OpCode::Cons),
            "car" => unary(self, OpCode::Car),
            "cdr" => unary(self, OpCode::Cdr),
            "list" if args.len() <= 64 => {
                for arg in args {
                    self.compile_expr(arg, false)?;
                    self.cur_mut().stack_depth += 1;
                }
                self.cur_mut().stack_depth = saved_depth;
                self.cur_mut()
                    .chunk
                    .emit(OpCode::MakeList, args.len() as u32, span);
                Ok(true)
            }
            "vector" if args.len() <= 64 => {
                for arg in args {
                    self.compile_expr(arg, false)?;
                    self.cur_mut().stack_depth += 1;
                }
                self.cur_mut().stack_depth = saved_depth;
                self.cur_mut()
                    .chunk
                    .emit(OpCode::MakeVector, args.len() as u32, span);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn compile_quote(&mut self, datum: &Datum, span: &SourceSpan) -> SchemeResult<()> {
        if let DatumKind::List(items) = &datum.kind
            && items.is_empty()
        {
            self.cur_mut().chunk.emit(OpCode::LoadNil, 0, span);
            return Ok(());
        }
        let val = Self::datum_to_value(self.heap, self.interner, datum)?;
        let idx = self.cur_mut().chunk.add_constant(val);
        self.cur_mut().chunk.emit(OpCode::LoadConst, idx, span);
        Ok(())
    }

    fn collect_mutated_vars(exprs: &[Datum]) -> HashSet<String> {
        fn walk(d: &Datum, mutated: &mut HashSet<String>) {
            let DatumKind::List(items) = &d.kind else {
                return;
            };
            let Some(first) = items.first() else {
                return;
            };
            if let Some(head) = first.symbol_name() {
                match head {
                    "quote" => return,
                    "set!" => {
                        if items.len() == 3
                            && let Some(target) = items[1].symbol_value()
                        {
                            mutated.insert(target.mangled_name());
                            walk(&items[2], mutated);
                        }
                        return;
                    }
                    "lambda" => {
                        for sub in &items[2..] {
                            walk(sub, mutated);
                        }
                        return;
                    }
                    "let" | "letrec" => {
                        if items.len() >= 3
                            && let DatumKind::List(bindings) = &items[1].kind
                        {
                            for b in bindings {
                                if let DatumKind::List(pair) = &b.kind
                                    && pair.len() == 2
                                {
                                    walk(&pair[1], mutated);
                                }
                            }
                            for sub in &items[2..] {
                                walk(sub, mutated);
                            }
                        }
                        return;
                    }
                    _ => {}
                }
            }
            for item in items {
                walk(item, mutated);
            }
        }
        let mut mutated = HashSet::new();
        for expr in exprs {
            walk(expr, &mut mutated);
        }
        mutated
    }
}
