use std::future::Future;
#[cfg(feature = "json")]
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::frontend::{SchemeError, SchemeResult};
use crate::jit::{JITStatistics, JITTieringConfig};
use crate::runtime::sandbox::SandboxConfig;
use crate::runtime::{CancellationToken, VMAsyncOutcome, VMAsyncResult};
#[cfg(feature = "network")]
use crate::stdlib::network::HttpTransport;
use crate::value::HeapStatistics;
use crate::value::heap_objects::{ControlPrimitiveKind, NativeArity};

use super::engine::Engine;
use super::register_fn::RegisterFn;
use super::value::{FromSchemeVal, IntoSchemeVal, SchemeFunction, SchemeValue, SymbolInfo};

/// Zero-dependency Future that yields once to the hosting async executor (`tokio`, `smol`, `gpui`, etc.).
struct YieldNow {
    yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Cooperative async wrapper around `Engine` (zero external runtime dependencies).
///
/// Works with any Rust async executor (`tokio`, `futures`, `smol`, `gpui` foreground/background tasks):
/// - True cooperative VM suspension across `.await` points for `register_async_fn` and `http-*` calls
///   (zero blocked OS threads).
/// - Cooperative time-slicing (`set_yield_interval`) so long CPU scripts yield regularly.
/// - Lock-free `CancellationToken` safe to trigger from any thread (e.g. `C-g` on the UI thread).
pub struct AsyncEngine {
    engine: Engine,
    cancel_token: CancellationToken,
}

impl Default for AsyncEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncEngine {
    /// Sandbox-safe constructor: no host capabilities. See [`Engine::new`].
    pub fn new() -> Self {
        Self::with_config(SandboxConfig::default(), JITTieringConfig::default())
    }

    /// Full-authority constructor for **trusted** host scripts. See [`Engine::new_unrestricted`].
    pub fn new_unrestricted() -> Self {
        Self::with_config(SandboxConfig::unrestricted(), JITTieringConfig::default())
    }

    pub fn with_config(sandbox: SandboxConfig, jit_config: JITTieringConfig) -> Self {
        let engine = Engine::with_config(sandbox, jit_config);
        let cancel_token = engine.cancellation_token();
        Self {
            engine,
            cancel_token,
        }
    }

    #[cfg(feature = "json")]
    pub fn from_sandbox_json(json: &str, jit_config: JITTieringConfig) -> SchemeResult<Self> {
        let engine = Engine::from_sandbox_json(json, jit_config)?;
        let cancel_token = engine.cancellation_token();
        Ok(Self {
            engine,
            cancel_token,
        })
    }

    #[cfg(feature = "json")]
    pub fn from_sandbox_file(
        path: impl AsRef<Path>,
        jit_config: JITTieringConfig,
    ) -> SchemeResult<Self> {
        let engine = Engine::from_sandbox_file(path, jit_config)?;
        let cancel_token = engine.cancellation_token();
        Ok(Self {
            engine,
            cancel_token,
        })
    }

    /// Returns a `Clone + Send + Sync` cancellation token safe to call from another thread (`C-g`).
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel_token.clone()
    }

    pub fn cancel(&self) {
        self.cancel_token.cancel();
    }

    // --- Synchronous Evaluation ---

    pub fn eval(&mut self, source: &str) -> SchemeResult<SchemeValue> {
        self.engine.eval(source)
    }

    pub fn eval_as<T: FromSchemeVal>(&mut self, source: &str) -> SchemeResult<T> {
        self.engine.eval_as(source)
    }

    // --- True Cooperative Async Evaluation & Time-Slicing ---

    pub async fn eval_async(&mut self, source: &str) -> SchemeResult<SchemeValue> {
        self.eval_async_named(source, "<eval-async>").await
    }

    pub async fn eval_async_named(
        &mut self,
        source: &str,
        source_name: &str,
    ) -> SchemeResult<SchemeValue> {
        let initial = self.engine.vm.start_async_eval(source, source_name)?;
        self.drive_async_loop(initial).await
    }

    pub async fn eval_async_as<T: FromSchemeVal>(&mut self, source: &str) -> SchemeResult<T> {
        let val = self.eval_async(source).await?;
        T::from_scheme_val(&val)
    }

    pub async fn call_async(
        &mut self,
        func: &SchemeFunction,
        args: &[SchemeValue],
    ) -> SchemeResult<SchemeValue> {
        if !func.same_heap(&self.engine.vm.heap.released_host_roots) {
            return Err(SchemeError::ffi(format!(
                "Cannot invoke SchemeFunction '{}': foreign engine",
                func.name()
            )));
        }
        let Some(callee) = self.engine.vm.heap.host_root_value(func.root_id()) else {
            return Err(SchemeError::ffi(format!(
                "Cannot invoke SchemeFunction '{}': GC root released",
                func.name()
            )));
        };
        let mut raw_args = Vec::with_capacity(args.len());
        for a in args {
            raw_args.push(self.engine.vm.import_value(a)?);
        }
        let initial = self.engine.vm.start_async_call(callee, &raw_args)?;
        self.drive_async_loop(initial).await
    }

    async fn drive_async_loop(&mut self, mut outcome: VMAsyncOutcome) -> SchemeResult<SchemeValue> {
        loop {
            match outcome {
                VMAsyncOutcome::Completed(final_val) => {
                    return Ok(self.engine.vm.export_value(final_val));
                }
                VMAsyncOutcome::Suspended(op) => {
                    if self.cancel_token.is_cancelled() {
                        return Err(SchemeError::Cancelled);
                    }
                    let result = op.await?;
                    if self.cancel_token.is_cancelled() {
                        return Err(SchemeError::Cancelled);
                    }
                    outcome = self.engine.vm.resume_async_eval(result)?;
                }
                VMAsyncOutcome::Yielded => {
                    if self.cancel_token.is_cancelled() {
                        return Err(SchemeError::Cancelled);
                    }
                    YieldNow { yielded: false }.await;
                    if self.cancel_token.is_cancelled() {
                        return Err(SchemeError::Cancelled);
                    }
                    outcome = self.engine.vm.resume_after_yield()?;
                }
            }
        }
    }

    // --- Function & Async Function Registration ---

    pub fn register_fn<M, F: RegisterFn<M>>(&mut self, name: &str, func: F) -> &mut Self {
        self.engine.register_fn(name, func);
        self
    }

    /// Registers an `async` Rust closure callable from Scheme inside `eval_async` / `call_async`.
    /// Cooperatively suspends the VM frame stack across `.await` without blocking threads.
    pub fn register_async_fn<F, Fut>(
        &mut self,
        name: &str,
        docstring: Option<&str>,
        func: F,
    ) -> &mut Self
    where
        F: Fn(Vec<SchemeValue>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = SchemeResult<SchemeValue>> + Send + 'static,
    {
        let f = Arc::new(func);
        let fn_name = name.to_string();
        self.engine.vm.register_native(
            name,
            NativeArity::AtLeast(0),
            ControlPrimitiveKind::None,
            docstring,
            move |vm, raw_args| {
                let args: Vec<SchemeValue> =
                    raw_args.iter().map(|&v| vm.export_value(v)).collect();
                if vm.allow_async_suspension && vm.call_function_depth == 0 {
                    let f_clone = Arc::clone(&f);
                    vm.pending_async_suspension = Some(Box::pin(async move {
                        let val = f_clone(args).await?;
                        Ok(VMAsyncResult::Value(val))
                    }));
                    return Ok(crate::value::Value::VOID);
                }
                Err(SchemeError::ffi(format!(
                    "Async function '{fn_name}' must be invoked via AsyncEngine::eval_async or call_async"
                )))
            },
        );
        self
    }

    // --- Configuration, Diagnostics & Stats ---

    /// Configures how many VM instructions run per cooperative time-slice in `eval_async`
    /// before yielding (defaults to `Some(50_000)`; pass `None` to disable periodic yielding).
    pub fn set_yield_interval(&mut self, instructions: Option<usize>) {
        self.engine.vm.yield_interval = instructions;
    }

    pub fn register_module(&mut self, name: impl Into<String>, source: impl Into<String>) {
        self.engine.register_module(name, source);
    }

    pub fn define(&mut self, name: &str, value: impl IntoSchemeVal) -> SchemeResult<()> {
        self.engine.define(name, value)
    }

    #[cfg(feature = "network")]
    pub fn set_http_transport(&mut self, transport: Arc<dyn HttpTransport>) {
        self.engine.set_http_transport(transport);
    }

    pub fn format_error(&self, error: &SchemeError) -> String {
        self.engine.format_error(error)
    }

    pub fn apropos(&self, query: &str) -> Vec<String> {
        self.engine.apropos(query)
    }

    pub fn describe(&self, name: &str) -> Option<SymbolInfo> {
        self.engine.describe(name)
    }

    pub fn collect_garbage(&mut self) {
        self.engine.collect_garbage();
    }

    pub fn heap_statistics(&self) -> HeapStatistics {
        self.engine.heap_statistics()
    }

    pub fn jit_statistics(&self) -> JITStatistics {
        self.engine.jit_statistics()
    }

    pub fn async_suspension_count(&self) -> u64 {
        self.engine.vm.async_suspensions_count
    }

    pub fn cooperative_yield_count(&self) -> u64 {
        self.engine.vm.cooperative_yield_count
    }

    pub fn inner(&self) -> &Engine {
        &self.engine
    }

    pub fn inner_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }
}
