use std::sync::Arc;

use crate::frontend::{SchemeError, SchemeResult};
use crate::value::Value;
use crate::value::heap_objects::*;

use super::vm::{CallFrame, VM};

impl VM {
    pub fn handle_apply(
        &mut self,
        callee_idx: usize,
        arg_count: usize,
        is_tail: bool,
    ) -> SchemeResult<bool> {
        let target_fn = self.stack[callee_idx + 1];
        let mut flat_args = Vec::new();
        if arg_count > 2 {
            flat_args.extend_from_slice(&self.stack[callee_idx + 2..callee_idx + arg_count]);
        }
        let tail_list = self.stack[callee_idx + arg_count];
        flat_args.extend(self.list_to_vec(tail_list, "apply")?);

        self.sp = callee_idx;
        self.ensure_stack_capacity(flat_args.len() + 2);
        self.push(target_fn);
        for a in &flat_args {
            self.push(*a);
        }
        self.dispatch_call(flat_args.len(), is_tail)
    }

    pub fn handle_call_cc(&mut self, callee_idx: usize, is_tail: bool) -> SchemeResult<()> {
        let proc = self.stack[callee_idx + 1];
        self.sp = callee_idx;

        let (snap_frames, snap_stack) = if is_tail && !self.frames.is_empty() {
            let caller_frame_count = self.frames.len() - 1;
            let top = &self.frames[caller_frame_count];
            let caller_stack_end = if top.has_callee_slot {
                top.base_slot - 1
            } else {
                top.base_slot
            };
            let frames = self.frames[..caller_frame_count]
                .iter()
                .map(|f| CallFrameSnapshot {
                    closure: f.closure,
                    ip: f.ip,
                    base_slot: f.base_slot,
                    prompt_tag: f.prompt_tag,
                })
                .collect();
            let stack = self.stack[..caller_stack_end].to_vec();
            (frames, stack)
        } else {
            let frames = self
                .frames
                .iter()
                .map(|f| CallFrameSnapshot {
                    closure: f.closure,
                    ip: f.ip,
                    base_slot: f.base_slot,
                    prompt_tag: f.prompt_tag,
                })
                .collect();
            let stack = self.stack[..self.sp].to_vec();
            (frames, stack)
        };

        let cont_obj = ContinuationObject {
            kind: ContinuationKind::Full,
            stack: snap_stack,
            frames: snap_frames,
            winders: self.winders.clone(),
            handlers: self.exception_handlers.clone(),
        };
        let cont_val = self
            .heap
            .allocate(HeapObject::Continuation(Box::new(cont_obj)))?;

        self.push(proc);
        self.push(cont_val);
        let _ = self.dispatch_call(1, is_tail)?;
        Ok(())
    }

    pub fn handle_call_with_prompt(
        &mut self,
        callee_idx: usize,
        arg_count: usize,
    ) -> SchemeResult<()> {
        let thunk = self.stack[callee_idx + 1];
        let tag = if arg_count >= 2 {
            self.stack[callee_idx + 2]
        } else {
            self.default_prompt_tag
        };
        self.sp = callee_idx;

        let depth_before = self.frames.len();
        self.push(thunk);
        let _ = self.dispatch_call(0, false)?;
        if self.frames.len() > depth_before {
            self.frames[depth_before].prompt_tag = Some(tag);
        }
        Ok(())
    }

    pub fn handle_shift_to_prompt(&mut self, callee_idx: usize) -> SchemeResult<()> {
        let tag = self.stack[callee_idx + 1];
        let handler = self.stack[callee_idx + 2];
        self.sp = callee_idx;

        let Some(prompt_frame_idx) = self
            .frames
            .iter()
            .rposition(|f| f.prompt_tag.is_some_and(|t| t.raw_bits == tag.raw_bits))
        else {
            return Err(self.runtime_error("shift: no enclosing continuation prompt matching tag"));
        };

        let prompt_frame = &self.frames[prompt_frame_idx];
        let prompt_stack_start = if prompt_frame.has_callee_slot {
            prompt_frame.base_slot - 1
        } else {
            prompt_frame.base_slot
        };

        let sliced_frames: Vec<CallFrameSnapshot> = self.frames[prompt_frame_idx..]
            .iter()
            .map(|f| CallFrameSnapshot {
                closure: f.closure,
                ip: f.ip,
                base_slot: f.base_slot - prompt_stack_start,
                prompt_tag: f.prompt_tag,
            })
            .collect();
        let sliced_stack = self.stack[prompt_stack_start..self.sp].to_vec();

        let cont_obj = ContinuationObject {
            kind: ContinuationKind::Delimited { prompt_tag: tag },
            stack: sliced_stack,
            frames: sliced_frames,
            winders: Vec::new(),
            handlers: Vec::new(),
        };
        let cont_val = self
            .heap
            .allocate(HeapObject::Continuation(Box::new(cont_obj)))?;

        self.frames.truncate(prompt_frame_idx);
        self.sp = prompt_stack_start;

        let depth_before = self.frames.len();
        self.push(handler);
        self.push(cont_val);
        let _ = self.dispatch_call(1, false)?;
        if self.frames.len() > depth_before {
            self.frames[depth_before].prompt_tag = Some(tag);
        }
        Ok(())
    }

    pub fn invoke_continuation(&mut self, cont_val: Value, argument: Value) -> SchemeResult<()> {
        let (kind, snap_stack, snap_frames, target_winders, target_handlers) = {
            let cont = self
                .heap
                .as_continuation(cont_val)
                .ok_or_else(|| self.runtime_error("Corrupted continuation"))?;
            (
                cont.kind,
                cont.stack.clone(),
                cont.frames.clone(),
                cont.winders.clone(),
                cont.handlers.clone(),
            )
        };

        match kind {
            ContinuationKind::Full => {
                self.transition_winders(&target_winders)?;
                if snap_stack.len() + 64 > self.stack.len() {
                    self.grow_stack(snap_stack.len() + 64);
                }
                for (i, &v) in snap_stack.iter().enumerate() {
                    self.stack[i] = v;
                }
                self.sp = snap_stack.len();
                self.frames.clear();
                for (idx, snap) in snap_frames.iter().enumerate() {
                    let (proto, captures) = {
                        let cl = self
                            .heap
                            .as_closure(snap.closure)
                            .ok_or_else(|| self.runtime_error("Corrupted continuation frame"))?;
                        (Arc::clone(&cl.prototype), cl.captures.clone())
                    };
                    self.frames.push(CallFrame {
                        closure: snap.closure,
                        prototype: proto,
                        captures,
                        ip: snap.ip,
                        base_slot: snap.base_slot,
                        has_callee_slot: idx > 0,
                        prompt_tag: snap.prompt_tag,
                    });
                }
                self.exception_handlers = target_handlers;
                self.push(argument);
            }
            ContinuationKind::Delimited { .. } => {
                let base_offset = self.sp;
                self.ensure_stack_capacity(snap_stack.len() + 4);
                for &v in &snap_stack {
                    self.stack[self.sp] = v;
                    self.sp += 1;
                }
                for snap in &snap_frames {
                    let (proto, captures) = {
                        let cl = self.heap.as_closure(snap.closure).ok_or_else(|| {
                            self.runtime_error("Corrupted delimited continuation frame")
                        })?;
                        (Arc::clone(&cl.prototype), cl.captures.clone())
                    };
                    self.frames.push(CallFrame {
                        closure: snap.closure,
                        prototype: proto,
                        captures,
                        ip: snap.ip,
                        base_slot: snap.base_slot + base_offset,
                        has_callee_slot: true,
                        prompt_tag: snap.prompt_tag,
                    });
                }
                self.push(argument);
            }
        }
        Ok(())
    }

    pub fn transition_winders(&mut self, target: &[Winder]) -> SchemeResult<()> {
        let mut common = 0usize;
        while common < self.winders.len()
            && common < target.len()
            && self.winders[common].id == target[common].id
        {
            common += 1;
        }
        while self.winders.len() > common {
            let exiting = self.winders.pop().unwrap();
            let _ = self.call_function(exiting.after, &[])?;
        }
        while self.winders.len() < target.len() {
            let entering = target[self.winders.len()];
            let _ = self.call_function(entering.before, &[])?;
            self.winders.push(entering);
        }
        Ok(())
    }

    pub fn handle_raise(&mut self, callee_idx: usize) -> SchemeResult<()> {
        let raised = self.stack[callee_idx + 1];
        self.sp = callee_idx;

        let Some(handler_fn) = self.exception_handlers.pop() else {
            self.last_raised_value = Some(raised);
            return Err(SchemeError::RaisedValue {
                description: self.format_value(raised, true),
                stack_trace: self.build_stack_trace(),
            });
        };

        self.push(handler_fn);
        self.push(raised);
        let _ = self.dispatch_call(1, false)?;
        Ok(())
    }

    pub fn handle_apply_values(&mut self, callee_idx: usize, is_tail: bool) -> SchemeResult<bool> {
        let consumer = self.stack[callee_idx + 1];
        let packet = self.stack[callee_idx + 2];
        self.sp = callee_idx;

        if let Some(mv) = self.heap.as_multi_values(packet).cloned() {
            self.ensure_stack_capacity(mv.len() + 2);
            self.push(consumer);
            for v in &mv {
                self.push(*v);
            }
            self.dispatch_call(mv.len(), is_tail)
        } else {
            self.ensure_stack_capacity(3);
            self.push(consumer);
            self.push(packet);
            self.dispatch_call(1, is_tail)
        }
    }

    pub fn handle_parameter_call(
        &mut self,
        param_val: Value,
        callee_idx: usize,
        arg_count: usize,
        is_tail: bool,
    ) -> SchemeResult<bool> {
        if arg_count > 1 {
            return Err(SchemeError::arity(
                "#<parameter>",
                "0 or 1",
                arg_count,
                self.current_span(),
            ));
        }
        let result = if arg_count == 0 {
            self.sp = callee_idx;
            self.heap
                .as_parameter(param_val)
                .map(|p| p.value)
                .unwrap_or(Value::VOID)
        } else {
            let raw_new = self.stack[callee_idx + 1];
            self.sp = callee_idx;
            let converter = self.heap.as_parameter(param_val).and_then(|p| p.converter);
            let converted = if let Some(conv) = converter {
                self.call_function(conv, &[raw_new])?
            } else {
                raw_new
            };
            if let Some(p) = self.heap.as_parameter_mut(param_val) {
                p.value = converted;
            }
            Value::VOID
        };
        Ok(self.complete_sync_call(result, is_tail))
    }
}
