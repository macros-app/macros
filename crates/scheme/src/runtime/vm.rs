use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::bytecode::{Compiler, OpCode, Prototype, PrototypeJitState};
use crate::frontend::parser::Parser;
use crate::frontend::{SchemeError, SchemeResult, SourceSpan, StackFrameInfo};
use crate::jit::{ARM64BaselineJIT, JITStatistics, JITTieringConfig, MAX_NATIVE_JIT_DEPTH};
use crate::macros::MacroExpander;
use crate::stdlib::StandardLibrary;
#[cfg(feature = "network")]
use crate::stdlib::network::{Http1Transport, HttpTransport};
use crate::value::heap_objects::*;
use crate::value::{Heap, SymbolInterner, Value};

use super::cancellation::CancellationToken;
use super::sandbox::{FilesystemPolicy, SandboxCapabilities, SandboxConfig};
#[cfg(feature = "async")]
use super::vm_async::AsyncOperation;

pub type OutputHandler = Box<dyn FnMut(&str) + Send>;

/// A single active activation record on the VM call stack.
#[derive(Clone)]
pub struct CallFrame {
    pub closure: Value,
    pub prototype: Arc<Prototype>,
    pub captures: Option<Arc<[Value]>>,
    pub ip: usize,
    /// Stack index of argument 0 (callee slot sits at `base_slot - 1` for non-root frames).
    pub base_slot: usize,
    pub has_callee_slot: bool,
    pub prompt_tag: Option<Value>,
}

/// High-performance stack-based bytecode virtual machine for Scheme.
pub struct VM {
    pub heap: Heap,
    pub interner: SymbolInterner,
    pub macro_expander: MacroExpander,

    /// Flat O(1) global variable table indexed by interned `u32` symbol ID (`Value::UNDEFINED` = unbound).
    pub globals_table: Vec<Value>,
    /// Flat value stack (active slice is `stack[0..sp]`).
    pub stack: Vec<Value>,
    pub sp: usize,

    pub frames: Vec<CallFrame>,
    pub winders: Vec<Winder>,
    pub exception_handlers: Vec<Value>,

    // Module system state
    pub loaded_modules: HashMap<String, Value>,
    pub virtual_modules: HashMap<String, String>,
    pub module_search_paths: Vec<String>,
    pub loading_modules: HashSet<String>,
    pub module_directory_stack: Vec<String>,

    // Sandboxing, I/O & diagnostics
    pub sandbox: SandboxConfig,
    pub instructions_executed: usize,
    pub(crate) fuel_remaining: usize,
    pub(crate) has_fuel_limit: bool,
    pub output_handler: Option<OutputHandler>,
    #[cfg(feature = "network")]
    pub http_transport: Arc<dyn HttpTransport>,
    pub source_registry: HashMap<String, String>,
    pub last_error_stack_trace: Vec<StackFrameInfo>,
    pub last_raised_value: Option<Value>,

    // Cooperative async suspension, time-slicing & lock-free cancellation (`C-g`)
    pub cancel_token: CancellationToken,
    pub allow_async_suspension: bool,
    #[cfg(feature = "async")]
    pub pending_async_suspension: Option<AsyncOperation>,
    pub yield_interval: Option<usize>,
    pub pending_async_yield: bool,
    pub call_function_depth: usize,
    pub async_suspensions_count: u64,
    pub cooperative_yield_count: u64,

    // Runtime singletons & counters
    pub default_prompt_tag: Value,
    pub stdin_port: Value,
    pub stdout_port: Value,
    pub stderr_port: Value,
    pub next_struct_type_id: u64,
    pub next_winder_id: u64,

    // Tiered JIT integration + plain mutable per-prototype state & global invalidation registry
    pub next_prototype_id: u32,
    pub jit_config: JITTieringConfig,
    pub jit_backend: ARM64BaselineJIT,
    pub jit_states: Vec<PrototypeJitState>,
    pub active_jit_prototypes: Vec<u32>,
    pub jit_global_dependents: HashMap<u32, Vec<u32>>,
    /// When a recursive JIT call hits `MAX_NATIVE_JIT_DEPTH` while the VM still
    /// has remaining `sandbox.max_call_depth` headroom, defer JIT re-entry until
    /// `frames.len()` unwinds below this depth so the heap VM stack finishes cleanly.
    jit_depth_fallback_until_frame: Option<usize>,
    gc_roots_buf: Vec<Value>,
}

impl VM {
    pub fn new(sandbox: SandboxConfig, jit_config: JITTieringConfig) -> Self {
        let mut heap = Heap::new(sandbox.max_heap_bytes);
        let default_prompt_tag = heap
            .allocate(HeapObject::PromptTag(PromptTagObject {
                name: "default-prompt".to_string(),
            }))
            .unwrap_or(Value::NIL);
        let stdin_port = heap
            .allocate(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Input,
                backing: PortBacking::StandardInput,
                is_binary: false,
                is_closed: false,
            })))
            .unwrap_or(Value::NIL);
        let stdout_port = heap
            .allocate(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Output,
                backing: PortBacking::StandardOutput,
                is_binary: false,
                is_closed: false,
            })))
            .unwrap_or(Value::NIL);
        let stderr_port = heap
            .allocate(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Output,
                backing: PortBacking::StandardError,
                is_binary: false,
                is_closed: false,
            })))
            .unwrap_or(Value::NIL);

        let mut module_search_paths = Vec::new();
        if let Some(paths) = &sandbox.modules.search_paths {
            module_search_paths.extend(paths.iter().cloned());
        }

        let mut vm = Self {
            heap,
            interner: SymbolInterner::new(),
            macro_expander: MacroExpander::new(),
            globals_table: Vec::with_capacity(512),
            stack: vec![Value::NIL; 4096],
            sp: 0,
            frames: Vec::with_capacity(128),
            winders: Vec::new(),
            exception_handlers: Vec::new(),
            loaded_modules: HashMap::new(),
            virtual_modules: HashMap::new(),
            module_search_paths,
            loading_modules: HashSet::new(),
            module_directory_stack: Vec::new(),
            sandbox,
            instructions_executed: 0,
            fuel_remaining: usize::MAX,
            has_fuel_limit: false,
            output_handler: None,
            #[cfg(feature = "network")]
            http_transport: Arc::new(Http1Transport),
            source_registry: HashMap::new(),
            last_error_stack_trace: Vec::new(),
            last_raised_value: None,
            cancel_token: CancellationToken::new(),
            allow_async_suspension: false,
            #[cfg(feature = "async")]
            pending_async_suspension: None,
            yield_interval: Some(50_000),
            pending_async_yield: false,
            call_function_depth: 0,
            async_suspensions_count: 0,
            cooperative_yield_count: 0,
            default_prompt_tag,
            stdin_port,
            stdout_port,
            stderr_port,
            next_struct_type_id: 1,
            next_winder_id: 1,
            next_prototype_id: 0,
            jit_config,
            jit_backend: ARM64BaselineJIT::new(),
            jit_states: Vec::new(),
            active_jit_prototypes: Vec::new(),
            jit_global_dependents: HashMap::new(),
            jit_depth_fallback_until_frame: None,
            gc_roots_buf: Vec::with_capacity(256),
        };

        StandardLibrary::install(&mut vm);
        vm
    }

    // --- Stack Helpers ---

    #[inline(always)]
    pub fn ensure_stack_capacity(&mut self, needed: usize) {
        if self.sp + needed > self.stack.len() {
            self.grow_stack(self.sp + needed);
        }
    }

    #[cold]
    pub fn grow_stack(&mut self, min_size: usize) {
        let next_size = (self.stack.len() * 2).max(min_size).max(4096);
        self.stack.resize(next_size, Value::NIL);
    }

    #[inline(always)]
    pub fn push(&mut self, value: Value) {
        if self.sp >= self.stack.len() {
            self.grow_stack(self.sp + 64);
        }
        self.stack[self.sp] = value;
        self.sp += 1;
    }

    #[inline(always)]
    pub fn pop(&mut self) -> Value {
        self.sp -= 1;
        self.stack[self.sp]
    }

    // --- Garbage Collection ---

    pub fn collect_garbage(&mut self) {
        let mut roots = std::mem::take(&mut self.gc_roots_buf);
        roots.clear();
        roots.push(self.default_prompt_tag);
        roots.push(self.stdin_port);
        roots.push(self.stdout_port);
        roots.push(self.stderr_port);
        for &v in &self.globals_table {
            if !v.is_undefined() && v.is_heap_object() {
                roots.push(v);
            }
        }
        for &v in &self.stack[..self.sp] {
            if v.is_heap_object() {
                roots.push(v);
            }
        }
        for fr in &self.frames {
            if fr.closure.is_heap_object() {
                roots.push(fr.closure);
            }
            if let Some(tag) = fr.prompt_tag
                && tag.is_heap_object()
            {
                roots.push(tag);
            }
        }
        for w in &self.winders {
            if w.before.is_heap_object() {
                roots.push(w.before);
            }
            if w.after.is_heap_object() {
                roots.push(w.after);
            }
        }
        for &h in &self.exception_handlers {
            if h.is_heap_object() {
                roots.push(h);
            }
        }
        for &m in self.loaded_modules.values() {
            if m.is_heap_object() {
                roots.push(m);
            }
        }
        if let Some(rv) = self.last_raised_value
            && rv.is_heap_object()
        {
            roots.push(rv);
        }
        self.heap.collect_garbage(&roots);
        self.gc_roots_buf = roots;

        // Reclaim native JIT code buffers (`mmap` pages) whose Prototype was swept by GC.
        if !self.active_jit_prototypes.is_empty() {
            let mut swept_any = false;
            self.active_jit_prototypes.retain(|&proto_id| {
                let idx = proto_id as usize;
                let Some(state) = self.jit_states.get_mut(idx) else {
                    return false;
                };
                let alive = state
                    .prototype_weak
                    .as_ref()
                    .is_some_and(|w| w.strong_count() > 0);
                if !alive {
                    state.compiled_entry = None;
                    state.prototype_weak = None;
                    state.jit_attempted = false;
                    swept_any = true;
                }
                alive && state.compiled_entry.is_some()
            });
            if swept_any && !self.jit_global_dependents.is_empty() {
                let jit_states = &self.jit_states;
                self.jit_global_dependents.retain(|_, deps| {
                    deps.retain(|&id| {
                        jit_states
                            .get(id as usize)
                            .is_some_and(|s| s.compiled_entry.is_some())
                    });
                    !deps.is_empty()
                });
            }
        }
    }

    #[inline]
    pub fn maybe_collect_garbage(&mut self) {
        if self.heap.needs_gc() {
            self.collect_garbage();
        }
    }

    /// Runs an allocation closure; if it hits `MemoryLimitExceeded`, runs a GC pass and retries once.
    pub fn alloc_with_gc<T>(
        &mut self,
        mut f: impl FnMut(&mut Heap) -> SchemeResult<T>,
    ) -> SchemeResult<T> {
        match f(&mut self.heap) {
            Ok(v) => Ok(v),
            Err(SchemeError::MemoryLimitExceeded { .. }) => {
                self.collect_garbage();
                f(&mut self.heap)
            }
            Err(e) => Err(e),
        }
    }

    /// Checks that `additional_bytes` fits within the configured heap memory budget,
    /// running a GC pass once if needed before rejecting with `MemoryLimitExceeded`.
    /// Any heap values in `roots` are kept alive across a triggered GC pass.
    /// Call this before eagerly allocating large Rust buffers (e.g. `make-vector`,
    /// `make-string`, `string-append`, `string-replace`) so untrusted inputs cannot
    /// bypass the sandbox heap cap or trigger a `capacity overflow` panic.
    pub fn reserve_memory_budget(
        &mut self,
        additional_bytes: usize,
        roots: &[Value],
    ) -> SchemeResult<()> {
        if self.heap.check_memory_budget(additional_bytes).is_err() {
            for &v in roots {
                self.heap.push_temp_root(v);
            }
            self.collect_garbage();
            for _ in roots {
                self.heap.pop_temp_root();
            }
            self.heap.check_memory_budget(additional_bytes)?;
        }
        Ok(())
    }

    /// Allocates an owned `HeapObject` without cloning on retry (collects garbage preemptively if budget would exceed limit).
    pub fn alloc_heap_object(&mut self, object: HeapObject) -> SchemeResult<Value> {
        let bytes = object.estimated_bytes();
        if self.heap.check_memory_budget(bytes).is_err() {
            self.collect_garbage();
        }
        self.heap.allocate(object)
    }

    #[inline]
    pub fn alloc_string(&mut self, s: String) -> SchemeResult<Value> {
        self.alloc_heap_object(HeapObject::String(s))
    }

    #[inline]
    pub fn alloc_bytevector(&mut self, bytes: Vec<u8>) -> SchemeResult<Value> {
        self.alloc_heap_object(HeapObject::Bytevector(bytes))
    }

    #[inline]
    pub fn alloc_bigint(&mut self, value: crate::value::BigInt) -> SchemeResult<Value> {
        if let Some(i) = value.to_i64() {
            if let Some(fix) = Value::from_fixnum(i) {
                return Ok(fix);
            }
            return self.alloc_heap_object(HeapObject::BoxedInt(i));
        }
        self.alloc_heap_object(HeapObject::BigInt(Box::new(value)))
    }

    #[inline]
    pub fn alloc_rational(&mut self, r: crate::value::Rational) -> SchemeResult<Value> {
        if r.is_integer() {
            return self.alloc_bigint(r.numerator);
        }
        self.alloc_heap_object(HeapObject::Rational(Box::new(r)))
    }

    // --- Sandbox & Capability Checks ---

    pub fn require_capability(
        &self,
        cap: SandboxCapabilities,
        operation: &str,
    ) -> SchemeResult<()> {
        if self.sandbox.capabilities.contains(cap) {
            return Ok(());
        }
        let cap_name = match cap {
            SandboxCapabilities::STANDARD_IO => "standardIO",
            SandboxCapabilities::FILE_READ => "fileRead",
            SandboxCapabilities::FILE_WRITE => "fileWrite",
            SandboxCapabilities::ENVIRONMENT => "environment",
            SandboxCapabilities::CLOCK => "clock",
            SandboxCapabilities::NETWORK => "network",
            _ => "custom",
        };
        Err(SchemeError::capability_denied(cap_name, operation))
    }

    pub fn require_file_read(&self, path: &str, operation: &str) -> SchemeResult<()> {
        self.require_capability(SandboxCapabilities::FILE_READ, operation)?;
        if FilesystemPolicy::is_path_allowed(path, self.sandbox.filesystem.allow_read.as_deref()) {
            Ok(())
        } else {
            Err(SchemeError::capability_denied(
                format!("fileRead({path})"),
                operation,
            ))
        }
    }

    pub fn require_file_write(&self, path: &str, operation: &str) -> SchemeResult<()> {
        self.require_capability(SandboxCapabilities::FILE_WRITE, operation)?;
        if FilesystemPolicy::is_path_allowed(path, self.sandbox.filesystem.allow_write.as_deref()) {
            Ok(())
        } else {
            Err(SchemeError::capability_denied(
                format!("fileWrite({path})"),
                operation,
            ))
        }
    }

    pub fn require_environment_variable(&self, name: &str, operation: &str) -> SchemeResult<()> {
        self.require_capability(SandboxCapabilities::ENVIRONMENT, operation)?;
        if self.sandbox.environment.allows(name) {
            Ok(())
        } else {
            Err(SchemeError::capability_denied(
                format!("environment({name})"),
                operation,
            ))
        }
    }

    pub fn require_network_url(&self, url: &str, operation: &str) -> SchemeResult<()> {
        self.require_capability(SandboxCapabilities::NETWORK, operation)?;
        if self.sandbox.network.allows_url(url) {
            Ok(())
        } else {
            Err(SchemeError::capability_denied(
                format!("network({url})"),
                operation,
            ))
        }
    }

    pub fn update_sandbox(&mut self, config: SandboxConfig) {
        self.heap.max_heap_bytes = config.max_heap_bytes;
        self.sandbox = config;
    }

    // --- Flat O(1) Global Table ---

    #[inline]
    pub fn set_global_slot(&mut self, id: u32, value: Value) {
        let idx = id as usize;
        if idx >= self.globals_table.len() {
            self.globals_table.resize(idx + 1, Value::UNDEFINED);
        }
        self.globals_table[idx] = value;
        if let Some(deps) = self.jit_global_dependents.remove(&id) {
            for proto_id in deps {
                if let Some(jit) = self.jit_states.get_mut(proto_id as usize) {
                    jit.compiled_entry = None;
                    jit.jit_attempted = false;
                }
            }
        }
    }

    #[inline]
    pub fn get_global_slot(&self, id: u32) -> Value {
        self.globals_table
            .get(id as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    }

    pub fn define_global(&mut self, name: &str, value: Value) {
        let id = self.interner.intern(name);
        self.set_global_slot(id, value);
    }

    pub fn get_global(&self, name: &str) -> Option<Value> {
        let id = self.interner.lookup(name)?;
        let val = self.get_global_slot(id);
        if val.is_undefined() { None } else { Some(val) }
    }

    pub fn defined_global_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .globals_table
            .iter()
            .enumerate()
            .filter(|(_, v)| !v.is_undefined())
            .map(|(idx, _)| self.interner.name(idx as u32).to_string())
            .collect();
        names.sort();
        names
    }

    pub fn register_native(
        &mut self,
        name: &str,
        arity: NativeArity,
        control_kind: ControlPrimitiveKind,
        docstring: Option<&str>,
        func: impl Fn(&mut VM, &[Value]) -> SchemeResult<Value> + Send + Sync + 'static,
    ) {
        let obj = HeapObject::NativeFunction(Box::new(NativeFunctionObject {
            name: name.to_string(),
            arity,
            docstring: docstring.map(str::to_string),
            control_kind,
            func: Arc::new(func),
        }));
        self.heap.disable_gc();
        let val = self.heap.allocate(obj);
        self.heap.enable_gc();
        if let Ok(v) = val {
            self.define_global(name, v);
        }
    }

    // --- Diagnostics & Source Tracking ---

    pub fn record_source(&mut self, source: &str, name: &str) {
        if self.source_registry.len() > 256 && !self.source_registry.contains_key(name) {
            self.source_registry.clear();
        }
        self.source_registry
            .insert(name.to_string(), source.to_string());
    }

    pub fn current_span(&self) -> Option<SourceSpan> {
        let frame = self.frames.last()?;
        let ip = frame.ip.saturating_sub(1);
        frame.prototype.chunk.span_at(ip).cloned()
    }

    pub fn build_stack_trace(&self) -> Vec<StackFrameInfo> {
        self.frames
            .iter()
            .rev()
            .map(|fr| {
                let ip = fr.ip.saturating_sub(1);
                let span = fr.prototype.chunk.span_at(ip).cloned();
                StackFrameInfo::new(fr.prototype.name.clone(), span)
            })
            .collect()
    }

    pub fn runtime_error(&self, message: impl Into<String>) -> SchemeError {
        SchemeError::RuntimeError {
            message: message.into(),
            span: self.current_span().map(Box::new),
            stack_trace: self.build_stack_trace(),
        }
    }

    pub fn format_error(&self, error: &SchemeError) -> String {
        error.render_diagnostic(
            |name| self.source_registry.get(name).map(String::as_str),
            &self.last_error_stack_trace,
        )
    }

    pub fn jit_statistics(&self) -> JITStatistics {
        JITStatistics {
            compiled_functions: self.jit_backend.compiled_count,
            native_invocations: self.jit_backend.native_invocations,
            osr_entries: self.jit_backend.osr_entries,
            deoptimizations: self.jit_backend.deoptimizations,
            jit_memory_available: self.jit_backend.is_jit_memory_available(),
        }
    }

    // --- Top-Level Evaluation & Disassembly ---

    pub fn disassemble(&mut self, source: &str, source_name: &str) -> SchemeResult<String> {
        let parsed = Parser::parse(source, source_name)?;
        let expanded = self.macro_expander.expand_all(&parsed)?;
        let proto = Compiler::compile_top_level(
            &mut self.heap,
            &mut self.interner,
            &mut self.next_prototype_id,
            &expanded,
            source_name,
        )?;
        Ok(proto.disassemble(&self.interner, &|v| self.format_value(v, true)))
    }

    pub fn reset_execution_state(&mut self) {
        self.sp = 0;
        self.frames.clear();
        self.winders.clear();
        self.exception_handlers.clear();
        self.last_raised_value = None;
        self.instructions_executed = 0;
        if let Some(lim) = self.sandbox.instruction_limit {
            self.fuel_remaining = lim;
            self.has_fuel_limit = true;
        } else {
            self.fuel_remaining = usize::MAX;
            self.has_fuel_limit = false;
        }
        #[cfg(feature = "async")]
        {
            self.pending_async_suspension = None;
        }
        self.pending_async_yield = false;
    }

    pub fn prepare_top_level_frame(&mut self, proto: Arc<Prototype>) -> SchemeResult<()> {
        self.reset_execution_state();
        let cl_val = self.alloc_with_gc(|h| {
            h.allocate(HeapObject::Closure(ClosureObject {
                prototype: Arc::clone(&proto),
                captures: None,
            }))
        })?;
        self.frames.push(CallFrame {
            closure: cl_val,
            prototype: proto,
            captures: None,
            ip: 0,
            base_slot: 0,
            has_callee_slot: false,
            prompt_tag: None,
        });
        Ok(())
    }

    pub fn eval(&mut self, source: &str, source_name: &str) -> SchemeResult<Value> {
        self.cancel_token.reset();
        self.eval_preserving_cancel(source, source_name)
    }

    pub fn eval_preserving_cancel(
        &mut self,
        source: &str,
        source_name: &str,
    ) -> SchemeResult<Value> {
        self.record_source(source, source_name);
        self.last_error_stack_trace.clear();

        let parsed = Parser::parse(source, source_name)?;
        let expanded = self.macro_expander.expand_all(&parsed)?;
        let proto = Compiler::compile_top_level(
            &mut self.heap,
            &mut self.interner,
            &mut self.next_prototype_id,
            &expanded,
            source_name,
        )?;
        self.prepare_top_level_frame(proto)?;

        match self.run_loop(0) {
            Ok(v) => Ok(v),
            Err(err) => {
                let trace = if err.stack_trace().is_empty() {
                    self.build_stack_trace()
                } else {
                    err.stack_trace().to_vec()
                };
                self.last_error_stack_trace = trace.clone();
                Err(err.with_stack_trace(trace))
            }
        }
    }

    /// Evaluates Scheme source nested inside an already-running evaluation (`eval-string`, `load`),
    /// preserving the caller's frames, stack, winders, exception handlers, and cancellation state.
    pub fn eval_nested(&mut self, source: &str, source_name: &str) -> SchemeResult<Value> {
        self.record_source(source, source_name);
        let parsed = Parser::parse(source, source_name)?;
        if parsed.is_empty() {
            return Ok(Value::VOID);
        }
        let expanded = self.macro_expander.expand_all(&parsed)?;
        let proto = Compiler::compile_top_level(
            &mut self.heap,
            &mut self.interner,
            &mut self.next_prototype_id,
            &expanded,
            source_name,
        )?;
        let cl_val = self.alloc_with_gc(|h| {
            h.allocate(HeapObject::Closure(ClosureObject {
                prototype: Arc::clone(&proto),
                captures: None,
            }))
        })?;
        self.call_function(cl_val, &[])
    }

    /// Evaluates a single datum nested inside an already-running evaluation (`(eval expr)`).
    pub fn eval_datum_nested(
        &mut self,
        datum: crate::frontend::datum::Datum,
        source_name: &str,
    ) -> SchemeResult<Value> {
        let expanded = self.macro_expander.expand_all(&[datum])?;
        let proto = Compiler::compile_top_level(
            &mut self.heap,
            &mut self.interner,
            &mut self.next_prototype_id,
            &expanded,
            source_name,
        )?;
        let cl_val = self.alloc_with_gc(|h| {
            h.allocate(HeapObject::Closure(ClosureObject {
                prototype: Arc::clone(&proto),
                captures: None,
            }))
        })?;
        self.call_function(cl_val, &[])
    }

    /// Parses, macroexpands, and compiles `source` without executing it.
    /// Restores the top-level macro table afterwards so transient `define-syntax` forms do not leak.
    pub fn check_compile(&mut self, source: &str, source_name: &str) -> SchemeResult<()> {
        let saved_macros = self.macro_expander.top_level_macros.clone();
        let res = (|| {
            let parsed = Parser::parse(source, source_name)?;
            let expanded = self.macro_expander.expand_all(&parsed)?;
            let _ = Compiler::compile_top_level(
                &mut self.heap,
                &mut self.interner,
                &mut self.next_prototype_id,
                &expanded,
                source_name,
            )?;
            Ok(())
        })();
        self.macro_expander.top_level_macros = saved_macros;
        res
    }

    /// Parses and macroexpands `source`, returning the formatted expanded S-expressions.
    pub fn macroexpand_source(&mut self, source: &str) -> SchemeResult<String> {
        let parsed = Parser::parse(source, "<macroexpand>")?;
        let expanded = self.macro_expander.expand_all(&parsed)?;
        Ok(expanded
            .iter()
            .map(crate::frontend::datum::Datum::format_sexp)
            .collect::<Vec<_>>()
            .join("\n\n"))
    }

    /// Re-entrantly calls a Scheme callable from Rust or a native primitive.
    pub fn call_function(&mut self, callee: Value, args: &[Value]) -> SchemeResult<Value> {
        let saved_frame_depth = self.frames.len();
        let saved_sp = self.sp;
        let saved_winders_len = self.winders.len();
        let saved_handlers_len = self.exception_handlers.len();
        let saved_allow_async = self.allow_async_suspension;
        self.allow_async_suspension = false;
        self.call_function_depth += 1;

        // If this is a standalone top-level call (not nested inside eval), ensure fuel is initialized.
        if saved_frame_depth == 0 {
            self.instructions_executed = 0;
            if let Some(lim) = self.sandbox.instruction_limit {
                self.fuel_remaining = lim;
                self.has_fuel_limit = true;
            } else {
                self.fuel_remaining = usize::MAX;
                self.has_fuel_limit = false;
            }
        }

        self.heap.push_temp_root(callee);
        let result = (|| {
            self.ensure_stack_capacity(args.len() + 2);
            self.push(callee);
            for &a in args {
                self.push(a);
            }
            let pushed_frame = self.dispatch_call(args.len(), false)?;
            if pushed_frame {
                self.run_loop(saved_frame_depth)
            } else {
                Ok(self.pop())
            }
        })();
        self.heap.pop_temp_root();
        self.call_function_depth -= 1;
        self.allow_async_suspension = saved_allow_async;

        match result {
            Ok(v) => Ok(v),
            Err(err) => {
                let trace = if err.stack_trace().is_empty() {
                    self.build_stack_trace()
                } else {
                    err.stack_trace().to_vec()
                };
                self.frames.truncate(saved_frame_depth);
                self.sp = saved_sp;
                self.winders.truncate(saved_winders_len);
                self.exception_handlers.truncate(saved_handlers_len);
                Err(err.with_stack_trace(trace))
            }
        }
    }

    // --- Call Dispatch & JIT Tiering ---

    /// Dispatches a call sitting on the stack as `[callee, arg0, ..., argN-1]`.
    /// Returns `true` if a bytecode frame was pushed (caller should continue `run_loop`),
    /// or `false` if the call completed synchronously and left its return value on the stack.
    pub fn dispatch_call(&mut self, arg_count: usize, is_tail: bool) -> SchemeResult<bool> {
        let callee_idx = self.sp - arg_count - 1;
        let callee = self.stack[callee_idx];

        if callee.is_closure() {
            let (proto, captures) = {
                let cl = self
                    .heap
                    .as_closure(callee)
                    .ok_or_else(|| self.runtime_error("Corrupted closure object"))?;
                (Arc::clone(&cl.prototype), cl.captures.clone())
            };

            // Check arity
            if proto.is_variadic {
                if arg_count < proto.arity {
                    return Err(SchemeError::arity(
                        proto.name.clone(),
                        format!("at least {}", proto.arity),
                        arg_count,
                        self.current_span(),
                    ));
                }
            } else if arg_count != proto.arity {
                return Err(SchemeError::arity(
                    proto.name.clone(),
                    proto.arity.to_string(),
                    arg_count,
                    self.current_span(),
                ));
            }

            // Tiered JIT invocation (non-variadic, capture-free, no fuel limit)
            if self.jit_config.enabled
                && !self.has_fuel_limit
                && !proto.is_variadic
                && captures.is_none()
                && let Some(jit_result) = self.try_invoke_jit(&proto, callee_idx + 1, arg_count)?
            {
                self.sp = callee_idx;
                return Ok(self.complete_sync_call(jit_result, is_tail));
            }

            // Pack variadic rest arguments into a list
            let final_arg_count = if proto.is_variadic {
                let rest_start = callee_idx + 1 + proto.arity;
                let rest_slice: Vec<Value> = self.stack[rest_start..self.sp].to_vec();
                let rest_list = self.alloc_with_gc(|h| h.make_list(&rest_slice))?;
                self.stack[rest_start] = rest_list;
                self.sp = rest_start + 1;
                proto.arity + 1
            } else {
                arg_count
            };

            if is_tail && let Some(top) = self.frames.last_mut() {
                let target_base = top.base_slot;
                // Copy new args down into the current frame's base_slot
                for i in 0..final_arg_count {
                    self.stack[target_base + i] = self.stack[callee_idx + 1 + i];
                }
                if top.has_callee_slot {
                    self.stack[target_base - 1] = callee;
                }
                self.sp = target_base + final_arg_count;
                top.closure = callee;
                top.prototype = proto;
                top.captures = captures;
                top.ip = 0;
                return Ok(true);
            }

            if self.frames.len() >= self.sandbox.max_call_depth {
                return Err(SchemeError::StackOverflow {
                    max_depth: self.sandbox.max_call_depth,
                });
            }

            self.frames.push(CallFrame {
                closure: callee,
                prototype: proto,
                captures,
                ip: 0,
                base_slot: callee_idx + 1,
                has_callee_slot: true,
                prompt_tag: None,
            });
            return Ok(true);
        }

        if callee.is_native_function() {
            let (arity, control_kind, func) = {
                let nf = self
                    .heap
                    .as_native_function(callee)
                    .ok_or_else(|| self.runtime_error("Corrupted native function object"))?;
                (nf.arity, nf.control_kind, Arc::clone(&nf.func))
            };

            if !arity.matches(arg_count) {
                let name = self
                    .heap
                    .as_native_function(callee)
                    .map(|nf| nf.name.clone())
                    .unwrap_or_else(|| "<native>".to_string());
                return Err(SchemeError::arity(
                    name,
                    arity.description(),
                    arg_count,
                    self.current_span(),
                ));
            }

            match control_kind {
                ControlPrimitiveKind::Apply => {
                    return self.handle_apply(callee_idx, arg_count, is_tail);
                }
                ControlPrimitiveKind::CallCC => {
                    self.handle_call_cc(callee_idx, is_tail)?;
                    return Ok(true);
                }
                ControlPrimitiveKind::CallWithPrompt => {
                    self.handle_call_with_prompt(callee_idx, arg_count)?;
                    return Ok(true);
                }
                ControlPrimitiveKind::ShiftToPrompt => {
                    self.handle_shift_to_prompt(callee_idx)?;
                    return Ok(true);
                }
                ControlPrimitiveKind::RaiseContinuable => {
                    self.handle_raise(callee_idx)?;
                    return Ok(true);
                }
                ControlPrimitiveKind::CallWithValues => {
                    return self.handle_apply_values(callee_idx, is_tail);
                }
                ControlPrimitiveKind::None => {}
            }

            let result = if arg_count <= 8 {
                let mut stack_args = [Value::NIL; 8];
                stack_args[..arg_count].copy_from_slice(&self.stack[callee_idx + 1..self.sp]);
                self.sp = callee_idx;
                func(self, &stack_args[..arg_count])?
            } else {
                let args_vec: Vec<Value> = self.stack[callee_idx + 1..self.sp].to_vec();
                self.sp = callee_idx;
                func(self, &args_vec)?
            };

            #[cfg(feature = "async")]
            if self.pending_async_suspension.is_some() {
                // Leave frame stack intact (caller pops result when resumed); unwind tail frame if tail-call
                if is_tail && let Some(popped) = self.frames.pop() {
                    let drop_to = if popped.has_callee_slot {
                        popped.base_slot - 1
                    } else {
                        popped.base_slot
                    };
                    self.sp = drop_to;
                }
                return Ok(true);
            }

            return Ok(self.complete_sync_call(result, is_tail));
        }

        if callee.is_continuation() {
            if arg_count > 1 && arg_count != 1 {
                // Support 0 or multiple values via MultiValuesObject!
            }
            let arg_val = if arg_count == 0 {
                self.alloc_with_gc(|h| h.allocate(HeapObject::MultiValues(Vec::new())))?
            } else if arg_count == 1 {
                self.stack[callee_idx + 1]
            } else {
                let vals = self.stack[callee_idx + 1..self.sp].to_vec();
                self.alloc_with_gc(|h| h.allocate(HeapObject::MultiValues(vals.clone())))?
            };
            self.sp = callee_idx;
            self.invoke_continuation(callee, arg_val)?;
            return Ok(true);
        }

        if callee.is_parameter() {
            return self.handle_parameter_call(callee, callee_idx, arg_count, is_tail);
        }

        Err(SchemeError::type_err(
            "procedure",
            self.type_name(callee),
            Some("application"),
            self.current_span(),
        ))
    }

    pub fn complete_sync_call(&mut self, result: Value, is_tail: bool) -> bool {
        if is_tail && let Some(popped) = self.frames.pop() {
            let drop_to = if popped.has_callee_slot {
                popped.base_slot - 1
            } else {
                popped.base_slot
            };
            self.sp = drop_to;
            self.push(result);
            return !self.frames.is_empty();
        }
        self.push(result);
        false
    }

    // --- JIT Invocation & OSR ---

    fn try_invoke_jit(
        &mut self,
        proto: &Arc<Prototype>,
        args_start: usize,
        arg_count: usize,
    ) -> SchemeResult<Option<Value>> {
        let idx = proto.id as usize;
        if idx >= self.jit_states.len() {
            self.jit_states
                .resize_with(idx + 1, PrototypeJitState::default);
        }
        let state = &mut self.jit_states[idx];
        state.invocation_count += 1;

        if state.compiled_entry.is_none()
            && !state.jit_attempted
            && state.invocation_count >= self.jit_config.compile_threshold
        {
            state.jit_attempted = true;
            let observed = &self.stack[args_start..args_start + arg_count];
            if let Some(compiled) = self.jit_backend.compile_if_supported(proto, observed) {
                if let Some(sym_id) = compiled.speculated_global_sym_id {
                    self.jit_global_dependents
                        .entry(sym_id)
                        .or_default()
                        .push(proto.id);
                }
                state.compiled_entry = Some(compiled);
                state.prototype_weak = Some(Arc::downgrade(proto));
                self.active_jit_prototypes.push(proto.id);
            }
        }

        if let Some(limit_frame) = self.jit_depth_fallback_until_frame {
            if self.frames.len() >= limit_frame {
                return Ok(None);
            }
            self.jit_depth_fallback_until_frame = None;
        }

        let Some(compiled) = state.compiled_entry.as_ref() else {
            return Ok(None);
        };

        let vm_remaining = self
            .sandbox
            .max_call_depth
            .saturating_sub(self.frames.len());
        if vm_remaining == 0 {
            return Ok(None);
        }
        let native_budget = vm_remaining.min(MAX_NATIVE_JIT_DEPTH);
        let mut control_block: [u64; 3] =
            [0, self.cancel_token.flag_ptr() as u64, native_budget as u64];
        match compiled.invoke(
            &self.stack[args_start..args_start + arg_count],
            self.heap.pair_cells.as_ptr(),
            &mut control_block,
        ) {
            Some(Ok(val)) => {
                self.jit_backend.native_invocations += 1;
                Ok(Some(val))
            }
            Some(Err(())) => {
                // Deoptimized (overflow, cancellation, call-depth limit, or type guard miss)
                self.jit_backend.deoptimizations += 1;
                if self.cancel_token.is_cancelled() {
                    return Err(SchemeError::Cancelled);
                }
                if control_block[2] == 0 {
                    if native_budget == vm_remaining {
                        return Err(SchemeError::StackOverflow {
                            max_depth: self.sandbox.max_call_depth,
                        });
                    }
                    self.jit_depth_fallback_until_frame = Some(self.frames.len());
                }
                Ok(None)
            }
            None => Ok(None),
        }
    }

    // --- Main Bytecode Interpreter Loop ---

    pub fn run_loop(&mut self, target_frame_depth: usize) -> SchemeResult<Value> {
        const CANCEL_POLL_QUANTUM: usize = 256;

        let mut slice_budget = if self.allow_async_suspension {
            self.yield_interval.unwrap_or(usize::MAX)
        } else {
            usize::MAX
        };

        loop {
            if self.frames.len() <= target_frame_depth {
                return Ok(if self.sp > 0 { self.pop() } else { Value::VOID });
            }

            // Load current frame metadata
            let frame_idx = self.frames.len() - 1;
            let proto = Arc::clone(&self.frames[frame_idx].prototype);
            let captures = self.frames[frame_idx].captures.clone();
            let base_slot = self.frames[frame_idx].base_slot;
            let code = &proto.chunk.code;
            let constants = &proto.chunk.constants;
            let mut ip = self.frames[frame_idx].ip;

            let mut quantum = CANCEL_POLL_QUANTUM;
            if self.has_fuel_limit {
                quantum = quantum.min(self.fuel_remaining);
            }
            if slice_budget != usize::MAX {
                quantum = quantum.min(slice_budget);
            }
            let mut quantum_start = quantum;

            'inner: loop {
                if quantum == 0 {
                    let ran = quantum_start;
                    self.instructions_executed += ran;
                    if self.has_fuel_limit {
                        self.fuel_remaining -= ran;
                        if self.fuel_remaining == 0 {
                            self.frames[frame_idx].ip = ip;
                            return Err(SchemeError::FuelExhausted {
                                limit: self.sandbox.instruction_limit.unwrap_or(0),
                            });
                        }
                    }
                    if slice_budget != usize::MAX {
                        slice_budget -= ran;
                        if slice_budget == 0 {
                            self.frames[frame_idx].ip = ip;
                            self.pending_async_yield = true;
                            return Ok(Value::VOID);
                        }
                    }
                    if self.cancel_token.is_cancelled() {
                        self.frames[frame_idx].ip = ip;
                        return Err(SchemeError::Cancelled);
                    }
                    quantum = CANCEL_POLL_QUANTUM;
                    if self.has_fuel_limit {
                        quantum = quantum.min(self.fuel_remaining);
                    }
                    if slice_budget != usize::MAX {
                        quantum = quantum.min(slice_budget);
                    }
                    quantum_start = quantum;
                }
                quantum -= 1;

                let instr = code[ip];
                ip += 1;

                match instr.opcode() {
                    OpCode::LoadConst => {
                        let val = constants[instr.operand() as usize];
                        self.push(val);
                    }
                    OpCode::LoadNil => self.push(Value::NIL),
                    OpCode::LoadTrue => self.push(Value::TRUE),
                    OpCode::LoadFalse => self.push(Value::FALSE),
                    OpCode::LoadVoid => self.push(Value::VOID),
                    OpCode::LoadUndefined => self.push(Value::UNDEFINED),
                    OpCode::LoadSmallInt => {
                        self.push(Value::from_fixnum_unchecked(instr.signed_operand() as i64));
                    }
                    OpCode::Pop => {
                        self.sp -= 1;
                    }
                    OpCode::Dup => {
                        let top = self.stack[self.sp - 1];
                        self.push(top);
                    }
                    OpCode::PopN => {
                        let n = instr.operand() as usize;
                        let top = self.stack[self.sp - 1];
                        self.sp -= n;
                        self.stack[self.sp - 1] = top;
                    }
                    OpCode::GetLocal => {
                        let v = self.stack[base_slot + instr.operand() as usize];
                        self.push(v);
                    }
                    OpCode::SetLocal => {
                        let v = self.stack[self.sp - 1];
                        self.stack[base_slot + instr.operand() as usize] = v;
                    }
                    OpCode::GetLocalBoxed => {
                        let box_val = self.stack[base_slot + instr.operand() as usize];
                        let inner = self.heap.box_value(box_val);
                        self.push(inner);
                    }
                    OpCode::SetLocalBoxed => {
                        let v = self.stack[self.sp - 1];
                        let box_val = self.stack[base_slot + instr.operand() as usize];
                        self.heap.set_box_value(box_val, v);
                    }
                    OpCode::MakeBox => {
                        self.frames[frame_idx].ip = ip;
                        let val = self.pop();
                        self.heap.push_temp_root(val);
                        let bx = self.alloc_with_gc(|h| h.make_box(val));
                        self.heap.pop_temp_root();
                        self.push(bx?);
                    }
                    OpCode::BoxLocal => {
                        self.frames[frame_idx].ip = ip;
                        let slot = base_slot + instr.operand() as usize;
                        let val = self.stack[slot];
                        let bx = self.alloc_with_gc(|h| h.make_box(val))?;
                        self.stack[slot] = bx;
                    }
                    OpCode::MakeClosure => {
                        self.frames[frame_idx].ip = ip;
                        let sub_proto =
                            Arc::clone(&proto.chunk.prototypes[instr.operand() as usize]);
                        let cap_arc: Option<Arc<[Value]>> = if sub_proto.captures.is_empty() {
                            None
                        } else {
                            let mut cap_vals = Vec::with_capacity(sub_proto.captures.len());
                            for desc in &sub_proto.captures {
                                if desc.is_local {
                                    cap_vals.push(self.stack[base_slot + desc.index as usize]);
                                } else if let Some(caps) = &captures {
                                    cap_vals.push(caps[desc.index as usize]);
                                }
                            }
                            Some(Arc::from(cap_vals))
                        };
                        let cl_val = self.alloc_with_gc(|h| {
                            h.allocate(HeapObject::Closure(ClosureObject {
                                prototype: Arc::clone(&sub_proto),
                                captures: cap_arc.clone(),
                            }))
                        })?;
                        self.push(cl_val);
                    }
                    OpCode::GetCapture => {
                        let v = captures.as_deref().unwrap()[instr.operand() as usize];
                        self.push(v);
                    }
                    OpCode::GetCaptureBoxed => {
                        let bx = captures.as_deref().unwrap()[instr.operand() as usize];
                        let inner = self.heap.box_value(bx);
                        self.push(inner);
                    }
                    OpCode::SetCaptureBoxed => {
                        let v = self.stack[self.sp - 1];
                        let bx = captures.as_deref().unwrap()[instr.operand() as usize];
                        self.heap.set_box_value(bx, v);
                    }
                    OpCode::DefineGlobal => {
                        let val = self.pop();
                        self.set_global_slot(instr.operand(), val);
                    }
                    OpCode::GetGlobal => {
                        let sym_id = instr.operand();
                        let val = self.get_global_slot(sym_id);
                        if val.is_undefined() {
                            self.frames[frame_idx].ip = ip;
                            return Err(SchemeError::unbound(
                                self.interner.name(sym_id),
                                self.current_span(),
                            ));
                        }
                        self.push(val);
                    }
                    OpCode::SetGlobal => {
                        let sym_id = instr.operand();
                        if self.get_global_slot(sym_id).is_undefined() {
                            self.frames[frame_idx].ip = ip;
                            return Err(SchemeError::unbound(
                                self.interner.name(sym_id),
                                self.current_span(),
                            ));
                        }
                        let val = self.stack[self.sp - 1];
                        self.set_global_slot(sym_id, val);
                    }
                    OpCode::Jump => {
                        let delta = instr.signed_operand();
                        if delta < 0 {
                            if self.cancel_token.is_cancelled() {
                                self.frames[frame_idx].ip = ip;
                                return Err(SchemeError::Cancelled);
                            }
                            if self.heap.needs_gc() {
                                self.frames[frame_idx].ip = ip;
                                self.collect_garbage();
                            }
                        }
                        ip = (ip as isize + delta as isize) as usize;
                    }
                    OpCode::JumpIfFalse => {
                        let cond = self.pop();
                        if !cond.is_truthy() {
                            ip = (ip as isize + instr.signed_operand() as isize) as usize;
                        }
                    }
                    OpCode::JumpIfFalsePeek => {
                        if !self.stack[self.sp - 1].is_truthy() {
                            ip = (ip as isize + instr.signed_operand() as isize) as usize;
                        }
                    }
                    OpCode::JumpIfTruePeek => {
                        if self.stack[self.sp - 1].is_truthy() {
                            ip = (ip as isize + instr.signed_operand() as isize) as usize;
                        }
                    }
                    OpCode::Call => {
                        self.frames[frame_idx].ip = ip;
                        let ran = quantum_start - quantum;
                        self.instructions_executed += ran;
                        if self.has_fuel_limit {
                            self.fuel_remaining -= ran;
                        }
                        if slice_budget != usize::MAX {
                            slice_budget -= ran;
                        }
                        quantum_start = quantum;
                        let arg_count = instr.operand() as usize;
                        if self.heap.needs_gc() {
                            self.collect_garbage();
                        }
                        let pushed = self.dispatch_call(arg_count, false)?;
                        #[cfg(feature = "async")]
                        if self.pending_async_suspension.is_some() {
                            return Ok(Value::VOID);
                        }
                        if pushed {
                            break 'inner;
                        }
                        if self.has_fuel_limit && quantum > self.fuel_remaining {
                            quantum = self.fuel_remaining;
                            quantum_start = quantum;
                        }
                    }
                    OpCode::TailCall => {
                        self.frames[frame_idx].ip = ip;
                        let ran = quantum_start - quantum;
                        self.instructions_executed += ran;
                        if self.has_fuel_limit {
                            self.fuel_remaining -= ran;
                        }
                        if slice_budget != usize::MAX {
                            slice_budget -= ran;
                        }
                        quantum_start = quantum;
                        let arg_count = instr.operand() as usize;
                        if self.heap.needs_gc() {
                            self.collect_garbage();
                        }
                        let _ = self.dispatch_call(arg_count, true)?;
                        #[cfg(feature = "async")]
                        if self.pending_async_suspension.is_some() {
                            return Ok(Value::VOID);
                        }
                        break 'inner;
                    }
                    OpCode::SelfTailCall => {
                        let arg_count = instr.operand() as usize;
                        let src_start = self.sp - arg_count;
                        for i in 0..arg_count {
                            self.stack[base_slot + i] = self.stack[src_start + i];
                        }
                        self.sp = base_slot + arg_count;
                        ip = 0;

                        if self.cancel_token.is_cancelled() {
                            self.frames[frame_idx].ip = 0;
                            return Err(SchemeError::Cancelled);
                        }
                        if self.heap.needs_gc() {
                            self.frames[frame_idx].ip = 0;
                            self.collect_garbage();
                        }

                        // On-Stack Replacement (OSR) promotion into native JIT!
                        if self.jit_config.enabled && !self.has_fuel_limit && captures.is_none() {
                            self.frames[frame_idx].ip = 0;
                            if let Some(osr_val) =
                                self.try_invoke_jit(&proto, base_slot, arg_count)?
                            {
                                self.jit_backend.osr_entries += 1;
                                let popped = self.frames.pop().unwrap();
                                let drop_to = if popped.has_callee_slot {
                                    popped.base_slot - 1
                                } else {
                                    popped.base_slot
                                };
                                self.sp = drop_to;
                                self.push(osr_val);
                                break 'inner;
                            }
                        }
                    }
                    OpCode::SelfCall => {
                        self.frames[frame_idx].ip = ip;
                        let arg_count = instr.operand() as usize;
                        if self.frames.len() >= self.sandbox.max_call_depth {
                            return Err(SchemeError::StackOverflow {
                                max_depth: self.sandbox.max_call_depth,
                            });
                        }
                        if self.heap.needs_gc() {
                            self.collect_garbage();
                        }
                        let self_closure = self.frames[frame_idx].closure;
                        let arg_start = self.sp - arg_count;
                        // Try JIT on self-recursive call
                        if self.jit_config.enabled
                            && !self.has_fuel_limit
                            && captures.is_none()
                            && let Some(jit_val) =
                                self.try_invoke_jit(&proto, arg_start, arg_count)?
                        {
                            self.sp = arg_start;
                            self.push(jit_val);
                            continue 'inner;
                        }
                        self.frames.push(CallFrame {
                            closure: self_closure,
                            prototype: Arc::clone(&proto),
                            captures: captures.clone(),
                            ip: 0,
                            base_slot: arg_start,
                            has_callee_slot: false,
                            prompt_tag: None,
                        });
                        break 'inner;
                    }
                    OpCode::ReturnVal => {
                        let ret = self.pop();
                        let popped = self.frames.pop().unwrap();
                        let drop_to = if popped.has_callee_slot {
                            popped.base_slot - 1
                        } else {
                            popped.base_slot
                        };
                        self.sp = drop_to;
                        self.push(ret);
                        break 'inner;
                    }

                    // --- Specialized Fast-Path Primitives ---
                    OpCode::Add2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum())
                            && let Some(sum) = ia.checked_add(ib)
                            && let Some(fix) = Value::from_fixnum(sum)
                        {
                            self.push(fix);
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_add(a, b)?;
                        self.push(res);
                    }
                    OpCode::Sub2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum())
                            && let Some(diff) = ia.checked_sub(ib)
                            && let Some(fix) = Value::from_fixnum(diff)
                        {
                            self.push(fix);
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_sub(a, b)?;
                        self.push(res);
                    }
                    OpCode::Mul2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum())
                            && let Some(prod) = ia.checked_mul(ib)
                            && let Some(fix) = Value::from_fixnum(prod)
                        {
                            self.push(fix);
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_mul(a, b)?;
                        self.push(res);
                    }
                    OpCode::Div2 => {
                        let b = self.pop();
                        let a = self.pop();
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_div(a, b)?;
                        self.push(res);
                    }
                    OpCode::Lt2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum()) {
                            self.push(Value::from_bool(ia < ib));
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_lt(a, b)?;
                        self.push(Value::from_bool(res));
                    }
                    OpCode::Le2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum()) {
                            self.push(Value::from_bool(ia <= ib));
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_le(a, b)?;
                        self.push(Value::from_bool(res));
                    }
                    OpCode::Gt2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum()) {
                            self.push(Value::from_bool(ia > ib));
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_gt(a, b)?;
                        self.push(Value::from_bool(res));
                    }
                    OpCode::Ge2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum()) {
                            self.push(Value::from_bool(ia >= ib));
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_ge(a, b)?;
                        self.push(Value::from_bool(res));
                    }
                    OpCode::NumEq2 => {
                        let b = self.pop();
                        let a = self.pop();
                        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum()) {
                            self.push(Value::from_bool(ia == ib));
                            continue 'inner;
                        }
                        self.frames[frame_idx].ip = ip;
                        let res = self.numeric_equal(a, b)?;
                        self.push(Value::from_bool(res));
                    }
                    OpCode::Eq => {
                        let b = self.pop();
                        let a = self.pop();
                        self.push(Value::from_bool(a.raw_bits == b.raw_bits));
                    }
                    OpCode::NotOp => {
                        let v = self.pop();
                        self.push(Value::from_bool(!v.is_truthy()));
                    }
                    OpCode::IsNull => {
                        let v = self.pop();
                        self.push(Value::from_bool(v.is_nil()));
                    }
                    OpCode::IsPair => {
                        let v = self.pop();
                        self.push(Value::from_bool(v.is_pair()));
                    }
                    OpCode::Cons => {
                        let cdr = self.pop();
                        let car = self.pop();
                        match self.heap.make_pair(car, cdr) {
                            Ok(pair) => self.push(pair),
                            Err(SchemeError::MemoryLimitExceeded { .. }) => {
                                self.frames[frame_idx].ip = ip;
                                self.heap.push_temp_root(car);
                                self.heap.push_temp_root(cdr);
                                self.collect_garbage();
                                let pair = self.heap.make_pair(car, cdr);
                                self.heap.pop_temp_root();
                                self.heap.pop_temp_root();
                                self.push(pair?);
                            }
                            Err(e) => {
                                self.frames[frame_idx].ip = ip;
                                return Err(e);
                            }
                        }
                    }
                    OpCode::Car => {
                        let v = self.pop();
                        if !v.is_pair() {
                            self.frames[frame_idx].ip = ip;
                            return Err(SchemeError::type_err(
                                "pair",
                                self.type_name(v),
                                Some("car"),
                                self.current_span(),
                            ));
                        }
                        self.push(self.heap.pair_car(v));
                    }
                    OpCode::Cdr => {
                        let v = self.pop();
                        if !v.is_pair() {
                            self.frames[frame_idx].ip = ip;
                            return Err(SchemeError::type_err(
                                "pair",
                                self.type_name(v),
                                Some("cdr"),
                                self.current_span(),
                            ));
                        }
                        self.push(self.heap.pair_cdr(v));
                    }
                    OpCode::MakeList => {
                        self.frames[frame_idx].ip = ip;
                        let n = instr.operand() as usize;
                        let start = self.sp - n;
                        let list = if n <= 8 {
                            let mut buf = [Value::NIL; 8];
                            buf[..n].copy_from_slice(&self.stack[start..self.sp]);
                            self.alloc_with_gc(|h| h.make_list(&buf[..n]))?
                        } else {
                            let elems: Vec<Value> = self.stack[start..self.sp].to_vec();
                            self.alloc_with_gc(|h| h.make_list(&elems))?
                        };
                        self.sp = start;
                        self.push(list);
                    }
                    OpCode::MakeVector => {
                        self.frames[frame_idx].ip = ip;
                        let n = instr.operand() as usize;
                        let start = self.sp - n;
                        let elems: Vec<Value> = self.stack[start..self.sp].to_vec();
                        let vec_val = self.alloc_heap_object(HeapObject::Vector(elems))?;
                        self.sp = start;
                        self.push(vec_val);
                    }
                    OpCode::Halt => {
                        let ran = quantum_start - quantum;
                        self.instructions_executed += ran;
                        if self.has_fuel_limit {
                            self.fuel_remaining -= ran;
                        }
                        return Ok(if self.sp > 0 { self.pop() } else { Value::VOID });
                    }
                }
            }

            let ran = quantum_start - quantum;
            self.instructions_executed += ran;
            if self.has_fuel_limit {
                self.fuel_remaining -= ran;
            }
            if slice_budget != usize::MAX {
                slice_budget -= ran;
            }
        }
    }
}
