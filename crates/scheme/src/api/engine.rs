#[cfg(feature = "json")]
use std::path::Path;
#[cfg(feature = "network")]
use std::sync::Arc;

use crate::frontend::{SchemeError, SchemeResult};
use crate::jit::{JITStatistics, JITTieringConfig};
use crate::runtime::sandbox::SandboxConfig;
use crate::runtime::{CancellationToken, VM};
#[cfg(feature = "network")]
use crate::stdlib::network::HttpTransport;
use crate::value::heap_objects::{ControlPrimitiveKind, NativeArity, UserData};
use crate::value::{HeapStatistics, Value};

use super::register_fn::{RegisterFn, RegisterMethod};
use super::value::{FromSchemeVal, IntoSchemeVal, SchemeFunction, SchemeValue, SymbolInfo};

/// Embeddable `macros-scheme` engine.
///
/// Each `Engine` owns an isolated bytecode VM, tracing GC heap, hygienic macro expander,
/// symbol interner, global environment, sandbox policy, and tiered ARM64 JIT.
pub struct Engine {
    pub(crate) vm: VM,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// Sandbox-safe constructor: no host capabilities (file, network, environment,
    /// clock, stdio are all denied). Use this default whenever scripts may be
    /// untrusted; trusted hosts must opt in with [`Engine::new_unrestricted`].
    pub fn new() -> Self {
        Self::with_config(SandboxConfig::default(), JITTieringConfig::default())
    }

    /// Full-authority constructor for **trusted** host scripts. Grants file, network,
    /// environment, clock, and stdio capabilities with no resource limits.
    pub fn new_unrestricted() -> Self {
        Self::with_config(SandboxConfig::unrestricted(), JITTieringConfig::default())
    }

    pub fn with_config(sandbox: SandboxConfig, jit_config: JITTieringConfig) -> Self {
        Self {
            vm: VM::new(sandbox, jit_config),
        }
    }

    #[cfg(feature = "json")]
    pub fn from_sandbox_json(json: &str, jit_config: JITTieringConfig) -> SchemeResult<Self> {
        let cfg = SandboxConfig::from_json(json)?;
        Ok(Self::with_config(cfg, jit_config))
    }

    #[cfg(feature = "json")]
    pub fn from_sandbox_file(
        path: impl AsRef<Path>,
        jit_config: JITTieringConfig,
    ) -> SchemeResult<Self> {
        let cfg = SandboxConfig::from_file(path)?;
        Ok(Self::with_config(cfg, jit_config))
    }

    // --- Evaluation ---

    pub fn eval(&mut self, source: &str) -> SchemeResult<SchemeValue> {
        self.eval_named(source, "<eval>")
    }

    pub fn eval_named(&mut self, source: &str, source_name: &str) -> SchemeResult<SchemeValue> {
        let raw = self.vm.eval(source, source_name)?;
        Ok(self.vm.export_value(raw))
    }

    /// Evaluates `source` without clearing an already-signalled `CancellationToken`.
    pub fn eval_preserving_cancel(
        &mut self,
        source: &str,
        source_name: &str,
    ) -> SchemeResult<SchemeValue> {
        let raw = self.vm.eval_preserving_cancel(source, source_name)?;
        Ok(self.vm.export_value(raw))
    }

    /// Parses, macroexpands, and compiles `source` without executing it (for LSP diagnostics).
    pub fn check_compile(&mut self, source: &str, source_name: &str) -> SchemeResult<()> {
        self.vm.check_compile(source, source_name)
    }

    /// Parses and macroexpands `source`, returning the formatted expanded forms.
    pub fn macroexpand(&mut self, source: &str) -> SchemeResult<String> {
        self.vm.macroexpand_source(source)
    }

    /// Resets transient execution and GC state after a caught panic in a host primitive.
    pub fn recover_after_panic(&mut self) {
        self.vm.reset_execution_state();
        self.vm.call_function_depth = 0;
        self.vm.heap.reset_transient_gc_state();
    }

    pub fn eval_as<T: FromSchemeVal>(&mut self, source: &str) -> SchemeResult<T> {
        self.eval_named_as(source, "<eval>")
    }

    pub fn eval_named_as<T: FromSchemeVal>(
        &mut self,
        source: &str,
        source_name: &str,
    ) -> SchemeResult<T> {
        let raw = self.vm.eval(source, source_name)?;
        T::from_vm_val(&mut self.vm, raw)
    }

    /// Calls a globally defined Scheme function by name.
    pub fn call(&mut self, function_name: &str, args: &[SchemeValue]) -> SchemeResult<SchemeValue> {
        let Some(callee) = self.vm.get_global(function_name) else {
            return Err(SchemeError::unbound(function_name, None));
        };
        let mut raw_args = Vec::with_capacity(args.len());
        for a in args {
            raw_args.push(self.vm.import_value(a)?);
        }
        let raw_result = self.vm.call_function(callee, &raw_args)?;
        Ok(self.vm.export_value(raw_result))
    }

    fn resolve_scheme_fn(&self, func: &SchemeFunction) -> SchemeResult<Value> {
        if !func.same_heap(&self.vm.heap.released_host_roots) {
            return Err(SchemeError::ffi(format!(
                "Cannot invoke SchemeFunction '{}': belongs to a different Engine",
                func.name()
            )));
        }
        self.vm.heap.host_root_value(func.root_id()).ok_or_else(|| {
            SchemeError::ffi(format!(
                "Cannot invoke SchemeFunction '{}': GC root was released",
                func.name()
            ))
        })
    }

    /// Invokes a GC-rooted `SchemeFunction` (e.g. a stored keybinding or hook lambda).
    pub fn call_fn(
        &mut self,
        func: &SchemeFunction,
        args: &[SchemeValue],
    ) -> SchemeResult<SchemeValue> {
        let callee = self.resolve_scheme_fn(func)?;
        let mut raw_args = Vec::with_capacity(args.len());
        for a in args {
            raw_args.push(self.vm.import_value(a)?);
        }
        let raw_result = self.vm.call_function(callee, &raw_args)?;
        Ok(self.vm.export_value(raw_result))
    }

    pub fn call_fn_as<T: FromSchemeVal>(
        &mut self,
        func: &SchemeFunction,
        args: &[SchemeValue],
    ) -> SchemeResult<T> {
        let callee = self.resolve_scheme_fn(func)?;
        let mut raw_args = Vec::with_capacity(args.len());
        for a in args {
            raw_args.push(self.vm.import_value(a)?);
        }
        let raw_result = self.vm.call_function(callee, &raw_args)?;
        T::from_vm_val(&mut self.vm, raw_result)
    }

    /// Zero-`SchemeValue` typed invocation of a 0-arg GC-rooted `SchemeFunction`.
    pub fn call_fn_0<R: FromSchemeVal>(&mut self, func: &SchemeFunction) -> SchemeResult<R> {
        let callee = self.resolve_scheme_fn(func)?;
        let raw_result = self.vm.call_function(callee, &[])?;
        R::from_vm_val(&mut self.vm, raw_result)
    }

    /// Zero-`SchemeValue` typed invocation of a 1-arg GC-rooted `SchemeFunction`.
    pub fn call_fn_1<A: IntoSchemeVal, R: FromSchemeVal>(
        &mut self,
        func: &SchemeFunction,
        a: A,
    ) -> SchemeResult<R> {
        let callee = self.resolve_scheme_fn(func)?;
        let va = a.into_vm_val(&mut self.vm)?;
        let raw_result = self.vm.call_function(callee, &[va])?;
        R::from_vm_val(&mut self.vm, raw_result)
    }

    /// Zero-`SchemeValue` typed invocation of a 2-arg GC-rooted `SchemeFunction`.
    pub fn call_fn_2<A: IntoSchemeVal, B: IntoSchemeVal, R: FromSchemeVal>(
        &mut self,
        func: &SchemeFunction,
        a: A,
        b: B,
    ) -> SchemeResult<R> {
        let callee = self.resolve_scheme_fn(func)?;
        let va = a.into_vm_val(&mut self.vm)?;
        self.vm.heap.push_temp_root(va);
        let vb = b.into_vm_val(&mut self.vm);
        self.vm.heap.pop_temp_root();
        let vb = vb?;
        let raw_result = self.vm.call_function(callee, &[va, vb])?;
        R::from_vm_val(&mut self.vm, raw_result)
    }

    /// Zero-`SchemeValue` typed invocation of a 3-arg GC-rooted `SchemeFunction`.
    pub fn call_fn_3<A: IntoSchemeVal, B: IntoSchemeVal, C: IntoSchemeVal, R: FromSchemeVal>(
        &mut self,
        func: &SchemeFunction,
        a: A,
        b: B,
        c: C,
    ) -> SchemeResult<R> {
        let callee = self.resolve_scheme_fn(func)?;
        let va = a.into_vm_val(&mut self.vm)?;
        self.vm.heap.push_temp_root(va);
        let vb = b.into_vm_val(&mut self.vm);
        let vb = match vb {
            Ok(v) => v,
            Err(e) => {
                self.vm.heap.pop_temp_root();
                return Err(e);
            }
        };
        self.vm.heap.push_temp_root(vb);
        let vc = c.into_vm_val(&mut self.vm);
        self.vm.heap.pop_temp_root();
        self.vm.heap.pop_temp_root();
        let vc = vc?;
        let raw_result = self.vm.call_function(callee, &[va, vb, vc])?;
        R::from_vm_val(&mut self.vm, raw_result)
    }

    // --- Globals ---

    pub fn define(&mut self, name: &str, value: impl IntoSchemeVal) -> SchemeResult<()> {
        let raw = value.into_vm_val(&mut self.vm)?;
        self.vm.define_global(name, raw);
        Ok(())
    }

    pub fn get(&mut self, name: &str) -> Option<SchemeValue> {
        let raw = self.vm.get_global(name)?;
        Some(self.vm.export_value(raw))
    }

    pub fn get_as<T: FromSchemeVal>(&mut self, name: &str) -> SchemeResult<Option<T>> {
        match self.get(name) {
            Some(v) => Ok(Some(T::from_scheme_val(&v)?)),
            None => Ok(None),
        }
    }

    // --- Ergonomic Rust FFI Registration ---

    /// Registers a typed Rust closure (0..=8 args, infallible or `Result` return).
    pub fn register_fn<M, F: RegisterFn<M>>(&mut self, name: &str, func: F) -> &mut Self {
        func.register_into(&mut self.vm, name, None);
        self
    }

    /// Registers a typed Rust closure with an Emacs-style docstring for `(procedure-doc ...)`.
    pub fn register_fn_with_doc<M, F: RegisterFn<M>>(
        &mut self,
        name: &str,
        docstring: &str,
        func: F,
    ) -> &mut Self {
        func.register_into(&mut self.vm, name, Some(docstring));
        self
    }

    /// Registers a variadic Rust closure accepting `&[SchemeValue]`.
    pub fn register_variadic<F>(
        &mut self,
        name: &str,
        docstring: Option<&str>,
        func: F,
    ) -> &mut Self
    where
        F: Fn(&[SchemeValue]) -> SchemeResult<SchemeValue> + Send + Sync + 'static,
    {
        self.vm.register_native(
            name,
            NativeArity::AtLeast(0),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let args: Vec<SchemeValue> = raw_args.iter().map(|&v| vm.export_value(v)).collect();
                let res = func(&args)?;
                vm.import_value(&res)
            },
        );
        self
    }

    /// Registers a custom `UserData` type and defines its `<TypeName>?` predicate.
    pub fn register_type<T: UserData>(&mut self) -> &mut Self {
        let pred_name = format!("{}?", T::type_name());
        let doc = format!("Returns #t if the value is a {}.", T::type_name());
        self.vm.register_native(
            &pred_name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            Some(&doc),
            |vm, args| {
                Ok(Value::from_bool(
                    vm.heap.as_custom(args[0]).is_some_and(|c| c.is::<T>()),
                ))
            },
        );
        self
    }

    /// Registers a typed method on a custom `UserData` type.
    pub fn register_method<T: UserData, M, F: RegisterMethod<T, M>>(
        &mut self,
        name: &str,
        docstring: Option<&str>,
        func: F,
    ) -> &mut Self {
        func.register_method_into(&mut self.vm, name, docstring);
        self
    }

    // --- Modules ---

    pub fn register_module(&mut self, name: impl Into<String>, source: impl Into<String>) {
        let name = name.into();
        self.vm.virtual_modules.insert(name.clone(), source.into());
        self.vm.loaded_modules.remove(&name);
    }

    pub fn add_module_search_path(&mut self, path: impl Into<String>) {
        self.vm.module_search_paths.push(path.into());
    }

    // --- Configuration, Diagnostics, GC, JIT & Introspection ---

    pub fn sandbox(&self) -> &SandboxConfig {
        &self.vm.sandbox
    }

    pub fn set_sandbox(&mut self, config: SandboxConfig) {
        self.vm.update_sandbox(config);
    }

    pub fn set_output_handler(&mut self, handler: Option<crate::runtime::vm::OutputHandler>) {
        self.vm.output_handler = handler;
    }

    #[cfg(feature = "network")]
    pub fn set_http_transport(&mut self, transport: Arc<dyn HttpTransport>) {
        self.vm.http_transport = transport;
    }

    pub fn format_error(&self, error: &SchemeError) -> String {
        self.vm.format_error(error)
    }

    pub fn disassemble(&mut self, source: &str) -> SchemeResult<String> {
        self.vm.disassemble(source, "<disasm>")
    }

    pub fn collect_garbage(&mut self) {
        self.vm.collect_garbage();
    }

    pub fn set_gc_threshold_bytes(&mut self, bytes: usize) {
        self.vm.heap.gc_threshold_bytes = bytes.max(1024);
    }

    pub fn heap_statistics(&self) -> HeapStatistics {
        self.vm.heap.statistics()
    }

    pub fn jit_statistics(&self) -> JITStatistics {
        self.vm.jit_statistics()
    }

    pub fn last_instruction_count(&self) -> usize {
        self.vm.instructions_executed
    }

    pub fn global_names(&self) -> Vec<String> {
        self.vm.defined_global_names()
    }

    pub fn has_global(&self, name: &str) -> bool {
        self.vm.get_global(name).is_some()
    }

    /// Returns all built-in derived syntax/macro forms plus user-defined top-level macros.
    pub fn macro_names(&self) -> Vec<String> {
        const BUILTIN_MACROS: &[&str] = &[
            "and",
            "or",
            "when",
            "unless",
            "cond",
            "case",
            "do",
            "delay",
            "let*",
            "letrec",
            "letrec*",
            "let-values",
            "let*-values",
            "define-values",
            "struct",
            "define-record-type",
            "match",
            "guard",
            "with-handler",
            "while",
            "case-lambda",
            "parameterize",
            "reset",
            "shift",
            "define-library",
        ];
        let mut names: Vec<String> = BUILTIN_MACROS.iter().map(|s| (*s).to_string()).collect();
        names.extend(self.vm.macro_expander.top_level_macros.keys().cloned());
        names.sort();
        names.dedup();
        names
    }

    /// Returns the docstring attached to a global procedure or native primitive, if any.
    pub fn get_doc(&self, name: &str) -> Option<String> {
        let val = self.vm.get_global(name)?;
        self.vm
            .heap
            .as_closure(val)
            .and_then(|cl| cl.prototype.docstring.clone())
            .or_else(|| {
                self.vm
                    .heap
                    .as_native_function(val)
                    .and_then(|nf| nf.docstring.clone())
            })
    }

    /// Lock-free cancellation token shared with the VM loop and ARM64 JIT back-edges.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.vm.cancel_token.clone()
    }

    /// Signals cancellation immediately (safe to call via a cloned `CancellationToken` from any thread).
    pub fn cancel(&self) {
        self.vm.cancel_token.cancel();
    }

    /// Returns all defined global symbol names matching `query` (case-insensitive substring).
    pub fn apropos(&self, query: &str) -> Vec<String> {
        let lower = query.to_lowercase();
        self.vm
            .defined_global_names()
            .into_iter()
            .filter(|n| n.to_lowercase().contains(&lower))
            .collect()
    }

    /// Introspects a global symbol for Emacs-style `describe-function` / `describe-variable` / jump-to-source.
    pub fn describe(&self, name: &str) -> Option<SymbolInfo> {
        let val = self.vm.get_global(name)?;
        if let Some(cl) = self.vm.heap.as_closure(val) {
            return Some(SymbolInfo {
                name: name.to_string(),
                kind: "procedure".to_string(),
                docstring: cl.prototype.docstring.clone(),
                source_span: cl.prototype.definition_span.clone(),
            });
        }
        if let Some(nf) = self.vm.heap.as_native_function(val) {
            return Some(SymbolInfo {
                name: name.to_string(),
                kind: "primitive".to_string(),
                docstring: nf.docstring.clone(),
                source_span: None,
            });
        }
        Some(SymbolInfo {
            name: name.to_string(),
            kind: self.vm.type_name(val).to_string(),
            docstring: None,
            source_span: None,
        })
    }
}
