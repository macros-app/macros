use std::future::Future;
use std::pin::Pin;

use crate::api::SchemeValue;
use crate::bytecode::Compiler;
use crate::frontend::SchemeResult;
use crate::frontend::parser::Parser;
#[cfg(feature = "network")]
use crate::stdlib::network::build_http_response_value;
use crate::value::Value;

use super::vm::VM;

/// Result produced by a cooperatively suspended async host call or async HTTP request.
pub enum VMAsyncResult {
    Value(SchemeValue),
    #[cfg(feature = "network")]
    HttpResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
}

/// Boxed Future for a cooperatively suspended async operation.
pub type AsyncOperation = Pin<Box<dyn Future<Output = SchemeResult<VMAsyncResult>> + Send>>;

/// Outcome of a suspendable / time-sliced VM execution quantum.
pub enum VMAsyncOutcome {
    Completed(Value),
    Suspended(AsyncOperation),
    Yielded,
}

impl VM {
    pub fn start_async_eval(
        &mut self,
        source: &str,
        source_name: &str,
    ) -> SchemeResult<VMAsyncOutcome> {
        self.record_source(source, source_name);
        self.last_error_stack_trace.clear();
        self.cancel_token.reset();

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
        self.run_async_slice()
    }

    pub fn start_async_call(
        &mut self,
        callee: Value,
        args: &[Value],
    ) -> SchemeResult<VMAsyncOutcome> {
        self.last_error_stack_trace.clear();
        self.cancel_token.reset();
        self.reset_execution_state();

        self.allow_async_suspension = true;
        self.heap.push_temp_root(callee);
        let dispatch_res = {
            self.ensure_stack_capacity(args.len() + 2);
            self.push(callee);
            for &arg in args {
                self.push(arg);
            }
            self.dispatch_call(args.len(), false)
        };
        self.heap.pop_temp_root();
        self.allow_async_suspension = false;
        let _ = dispatch_res?;

        if let Some(op) = self.pending_async_suspension.take() {
            self.async_suspensions_count += 1;
            return Ok(VMAsyncOutcome::Suspended(op));
        }
        if self.frames.is_empty() {
            let val = if self.sp > 0 { self.pop() } else { Value::VOID };
            return Ok(VMAsyncOutcome::Completed(val));
        }
        self.run_async_slice()
    }

    pub fn resume_async_eval(
        &mut self,
        async_result: VMAsyncResult,
    ) -> SchemeResult<VMAsyncOutcome> {
        let resumed_val = match async_result {
            VMAsyncResult::Value(sv) => self.import_value(&sv)?,
            #[cfg(feature = "network")]
            VMAsyncResult::HttpResponse {
                status,
                headers,
                body,
            } => build_http_response_value(self, status, &headers, &body)?,
        };

        if self.frames.is_empty() {
            return Ok(VMAsyncOutcome::Completed(resumed_val));
        }

        self.push(resumed_val);
        self.run_async_slice()
    }

    pub fn resume_after_yield(&mut self) -> SchemeResult<VMAsyncOutcome> {
        if self.frames.is_empty() {
            let val = if self.sp > 0 { self.pop() } else { Value::VOID };
            return Ok(VMAsyncOutcome::Completed(val));
        }
        self.run_async_slice()
    }

    fn run_async_slice(&mut self) -> SchemeResult<VMAsyncOutcome> {
        self.allow_async_suspension = true;
        self.pending_async_yield = false;
        let res = self.run_loop(0);
        self.allow_async_suspension = false;

        match res {
            Ok(val) => {
                if let Some(op) = self.pending_async_suspension.take() {
                    self.async_suspensions_count += 1;
                    return Ok(VMAsyncOutcome::Suspended(op));
                }
                if self.pending_async_yield {
                    self.pending_async_yield = false;
                    self.cooperative_yield_count += 1;
                    return Ok(VMAsyncOutcome::Yielded);
                }
                Ok(VMAsyncOutcome::Completed(val))
            }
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
}
