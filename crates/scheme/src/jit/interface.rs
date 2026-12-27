#[cfg(feature = "jit")]
use std::collections::HashMap;
#[cfg(feature = "jit")]
use std::ffi::c_void;

#[cfg(feature = "jit")]
use crate::bytecode::OpCode;
use crate::bytecode::Prototype;
use crate::value::{PairCell, Value};

#[cfg(feature = "jit")]
use super::arm64_assembler::{ARM64Assembler, ARM64JITBuffer, Condition, Reg};
#[cfg(feature = "jit")]
use super::x86_64_assembler::{Gpr, X86Assembler, X86Cond, X86JITBuffer};

/// Configuration for the tiered JIT compilation pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JITTieringConfig {
    pub enabled: bool,
    pub compile_threshold: u64,
}

impl Default for JITTieringConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            compile_threshold: 1000,
        }
    }
}

impl JITTieringConfig {
    pub const DISABLED: Self = Self {
        enabled: false,
        compile_threshold: u64::MAX,
    };
}

/// Statistics for the JIT tiering subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JITStatistics {
    pub compiled_functions: usize,
    pub native_invocations: u64,
    pub osr_entries: u64,
    pub deoptimizations: u64,
    pub jit_memory_available: bool,
}

/// Maximum native stack depth a JIT-compiled recursive function may consume
/// before deoptimizing to the heap-backed VM call stack (or raising
/// `StackOverflow` when `sandbox.max_call_depth` is reached).
///
/// Each recursive JIT frame is 96 bytes, so 2048 frames use at most ~196 KiB
/// of native stack — safe even on constrained worker threads.
pub const MAX_NATIVE_JIT_DEPTH: usize = 2048;

pub type FixnumEntry = extern "C" fn(*const i64, *mut u64) -> i64;
pub type Float64Entry = extern "C" fn(*const f64, *mut u64) -> f64;
pub type GuardedValueEntry = extern "C" fn(*const u64, *const PairCell, *mut u64) -> u64;

pub enum JITEntryKind {
    Fixnum(FixnumEntry),
    Float64(Float64Entry),
    GuardedValue(GuardedValueEntry),
}

#[allow(dead_code)]
pub enum JITCodeBuffer {
    #[cfg(feature = "jit")]
    Arm64(ARM64JITBuffer),
    #[cfg(feature = "jit")]
    X86_64(X86JITBuffer),
    #[cfg(not(feature = "jit"))]
    Disabled,
}

pub struct JITCompiledFunction {
    pub _buffer: JITCodeBuffer,
    pub kind: JITEntryKind,
    pub arity: usize,
    pub speculated_global_sym_id: Option<u32>,
}

impl JITCompiledFunction {
    /// Attempts to invoke this compiled entry point for `args`.
    /// Returns:
    /// - `None` if argument types don't match this tier (caller falls back to interpreter without deopt penalty),
    /// - `Some(Ok(value))` on native completion,
    /// - `Some(Err(()))` if native code deoptimized (overflow, type guard miss, or `C-g` cancellation).
    pub fn invoke(
        &self,
        args: &[Value],
        pair_cells_ptr: *const PairCell,
        control_block: &mut [u64; 3],
    ) -> Option<Result<Value, ()>> {
        if args.len() != self.arity {
            return None;
        }
        match self.kind {
            JITEntryKind::Fixnum(entry) => {
                let mut raw = [0i64; 4];
                for (i, &a) in args.iter().enumerate() {
                    raw[i] = a.as_fixnum()?;
                }
                let result = entry(raw.as_ptr(), control_block.as_mut_ptr());
                if control_block[0] != 0 {
                    return Some(Err(()));
                }
                match Value::from_fixnum(result) {
                    Some(v) => Some(Ok(v)),
                    None => Some(Err(())),
                }
            }
            JITEntryKind::Float64(entry) => {
                let mut raw = [0.0f64; 4];
                for (i, &a) in args.iter().enumerate() {
                    if let Some(f) = a.as_float() {
                        raw[i] = f;
                    } else {
                        raw[i] = a.as_fixnum()? as f64;
                    }
                }
                let result = entry(raw.as_ptr(), control_block.as_mut_ptr());
                if control_block[0] != 0 {
                    return Some(Err(()));
                }
                Some(Ok(Value::from_float(result)))
            }
            JITEntryKind::GuardedValue(entry) => {
                let mut raw = [0u64; 4];
                for (i, &a) in args.iter().enumerate() {
                    raw[i] = a.raw_bits;
                }
                let result_bits = entry(raw.as_ptr(), pair_cells_ptr, control_block.as_mut_ptr());
                if control_block[0] != 0 {
                    return Some(Err(()));
                }
                Some(Ok(Value::from_raw(result_bits)))
            }
        }
    }
}

#[cfg(feature = "jit")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AbstractSlot {
    Value,
    SelfCallee,
}

/// Pure-Rust 3-tier baseline JIT coordinator (supports both AArch64 and x86-64).
pub struct ARM64BaselineJIT {
    pub compiled_count: usize,
    pub native_invocations: u64,
    pub osr_entries: u64,
    pub deoptimizations: u64,
    cached_jit_available: Option<bool>,
}

/// Architecture-neutral alias for the tiered baseline JIT coordinator.
pub type BaselineJIT = ARM64BaselineJIT;

impl Default for ARM64BaselineJIT {
    fn default() -> Self {
        Self::new()
    }
}

impl ARM64BaselineJIT {
    pub fn new() -> Self {
        Self {
            compiled_count: 0,
            native_invocations: 0,
            osr_entries: 0,
            deoptimizations: 0,
            cached_jit_available: None,
        }
    }

    fn probe_jit_memory() -> bool {
        #[cfg(all(feature = "jit", target_arch = "aarch64"))]
        {
            let mut probe = ARM64Assembler::new();
            probe.ret();
            ARM64JITBuffer::new(&probe.words).is_some()
        }
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            let mut probe = X86Assembler::new();
            probe.ret();
            X86JITBuffer::new(&probe.bytes).is_some()
        }
        #[cfg(not(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64"))))]
        {
            false
        }
    }

    pub fn is_jit_memory_available(&self) -> bool {
        if let Some(cached) = self.cached_jit_available {
            return cached;
        }
        Self::probe_jit_memory()
    }

    pub fn compile_if_supported(
        &mut self,
        prototype: &Prototype,
        observed_args: &[Value],
    ) -> Option<JITCompiledFunction> {
        let avail = match self.cached_jit_available {
            Some(v) => v,
            None => {
                let ok = Self::probe_jit_memory();
                self.cached_jit_available = Some(ok);
                ok
            }
        };
        if !avail
            || prototype.is_variadic
            || !prototype.captures.is_empty()
            || prototype.arity > 4
            || prototype.chunk.code.is_empty()
        {
            return None;
        }

        let has_float_arg = observed_args.iter().any(|a| a.is_float());
        let all_numeric = observed_args.iter().all(|a| a.is_fixnum() || a.is_float());
        let has_heap_arg = observed_args.iter().any(|a| a.is_pair() || a.is_nil());

        #[cfg(all(feature = "jit", target_arch = "aarch64"))]
        {
            if !has_float_arg
                && !has_heap_arg
                && let Some(fn_obj) = self.compile_fixnum(prototype)
            {
                return Some(fn_obj);
            }
            if all_numeric
                && !has_heap_arg
                && let Some(fn_obj) = self.compile_float64(prototype)
            {
                return Some(fn_obj);
            }
            if let Some(fn_obj) = self.compile_guarded_value(prototype) {
                return Some(fn_obj);
            }
            if has_float_arg {
                return self.compile_float64(prototype);
            }
            None
        }

        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        {
            if !has_float_arg
                && !has_heap_arg
                && let Some(fn_obj) = self.compile_fixnum_x86(prototype)
            {
                return Some(fn_obj);
            }
            if all_numeric
                && !has_heap_arg
                && let Some(fn_obj) = self.compile_float64_x86(prototype)
            {
                return Some(fn_obj);
            }
            if let Some(fn_obj) = self.compile_guarded_value_x86(prototype) {
                return Some(fn_obj);
            }
            if has_float_arg {
                return self.compile_float64_x86(prototype);
            }
            None
        }

        #[cfg(not(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64"))))]
        {
            let _ = (has_float_arg, all_numeric, has_heap_arg);
            None
        }
    }

    #[cfg(feature = "jit")]
    pub(crate) fn record_branch_target(
        target_ip: isize,
        code_count: usize,
        stack: &[AbstractSlot],
        stacks_at_ip: &mut [Option<Vec<AbstractSlot>>],
        worklist: &mut Vec<usize>,
    ) -> bool {
        if target_ip < 0 || (target_ip as usize) >= code_count {
            return false;
        }
        let tip = target_ip as usize;
        if let Some(existing) = &stacks_at_ip[tip] {
            return existing.as_slice() == stack;
        }
        stacks_at_ip[tip] = Some(stack.to_vec());
        worklist.push(tip);
        true
    }

    #[cfg(feature = "jit")]
    pub(crate) fn value_slot_count(stack: &[AbstractSlot]) -> usize {
        stack.iter().filter(|&&s| s == AbstractSlot::Value).count()
    }

    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn int_comparison_condition(op: OpCode) -> Option<Condition> {
        match op {
            OpCode::Lt2 => Some(Condition::Lt),
            OpCode::Le2 => Some(Condition::Le),
            OpCode::Gt2 => Some(Condition::Gt),
            OpCode::Ge2 => Some(Condition::Ge),
            OpCode::NumEq2 => Some(Condition::Eq),
            _ => None,
        }
    }

    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn x86_int_comparison_condition(op: OpCode) -> Option<X86Cond> {
        match op {
            OpCode::Lt2 => Some(X86Cond::Lt),
            OpCode::Le2 => Some(X86Cond::Le),
            OpCode::Gt2 => Some(X86Cond::Gt),
            OpCode::Ge2 => Some(X86Cond::Ge),
            OpCode::NumEq2 => Some(X86Cond::Eq),
            _ => None,
        }
    }

    /// Emits a 3-instruction lock-free cancellation check against `control_block[1]` (`cancel_flag_ptr`),
    /// branching to the deoptimization stub if `C-g` / `engine.cancel()` has been triggered.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn emit_cancel_check(
        asm: &mut ARM64Assembler,
        control_ptr: Reg,
        scratch: Reg,
        deopt_patches: &mut Vec<usize>,
    ) {
        asm.ldr(scratch, control_ptr, 8);
        asm.ldr(scratch, scratch, 0);
        deopt_patches.push(asm.cbnz(scratch, 0));
    }

    /// Emits an x86-64 lock-free cancellation check against `control_block[1]` (`cancel_flag_ptr`).
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn emit_cancel_check_x86(
        asm: &mut X86Assembler,
        control_ptr: Gpr,
        scratch: Gpr,
        deopt_patches: &mut Vec<usize>,
    ) {
        asm.mov_rm(scratch, control_ptr, 8);
        asm.mov_rm(scratch, scratch, 0);
        asm.test_rr(scratch, scratch);
        deopt_patches.push(asm.jcc_rel32(X86Cond::Ne));
    }

    /// Emits an AArch64 recursion-depth guard against `control_block[2]`
    /// (`remaining_call_depth`): deoptimizes when 0, else decrements by 1.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn emit_depth_enter_arm64(
        asm: &mut ARM64Assembler,
        control_ptr: Reg,
        deopt_patches: &mut Vec<usize>,
    ) {
        asm.ldr(Reg::X16, control_ptr, 16);
        deopt_patches.push(asm.cbz(Reg::X16, 0));
        asm.movz(Reg::X17, 1, 0);
        asm.sub(Reg::X16, Reg::X16, Reg::X17);
        asm.str(Reg::X16, control_ptr, 16);
    }

    /// Restores `control_block[2]` by +1 on normal return from a recursive
    /// AArch64 JIT frame so tree recursion tracks live stack depth.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn emit_depth_leave_arm64(asm: &mut ARM64Assembler, control_ptr: Reg) {
        asm.ldr(Reg::X16, control_ptr, 16);
        asm.movz(Reg::X17, 1, 0);
        asm.add(Reg::X16, Reg::X16, Reg::X17);
        asm.str(Reg::X16, control_ptr, 16);
    }

    /// Checks `control_block[0]` after a recursive AArch64 call so a callee
    /// deopt/overflow unwinds immediately without executing sibling branches.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn emit_deopt_check_arm64(
        asm: &mut ARM64Assembler,
        control_ptr: Reg,
        deopt_patches: &mut Vec<usize>,
    ) {
        asm.ldr(Reg::X16, control_ptr, 0);
        deopt_patches.push(asm.cbnz(Reg::X16, 0));
    }

    /// Emits an x86-64 recursion-depth guard against `control_block[2]`
    /// (`remaining_call_depth`): deoptimizes when 0, else decrements by 1.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn emit_depth_enter_x86(
        asm: &mut X86Assembler,
        control_ptr: Gpr,
        scratch: Gpr,
        scratch2: Gpr,
        deopt_patches: &mut Vec<usize>,
    ) {
        asm.mov_rm(scratch, control_ptr, 16);
        asm.test_rr(scratch, scratch);
        deopt_patches.push(asm.jcc_rel32(X86Cond::Eq));
        asm.mov_imm64(scratch2, 1);
        asm.sub_rr(scratch, scratch2);
        asm.mov_mr(control_ptr, 16, scratch);
    }

    /// Restores `control_block[2]` by +1 on normal return from a recursive
    /// x86-64 JIT frame so tree recursion tracks live stack depth.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn emit_depth_leave_x86(
        asm: &mut X86Assembler,
        control_ptr: Gpr,
        scratch: Gpr,
        scratch2: Gpr,
    ) {
        asm.mov_rm(scratch, control_ptr, 16);
        asm.mov_imm64(scratch2, 1);
        asm.add_rr(scratch, scratch2);
        asm.mov_mr(control_ptr, 16, scratch);
    }

    /// Checks `control_block[0]` after a recursive x86-64 call so a callee
    /// deopt/overflow unwinds immediately without executing sibling branches.
    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn emit_deopt_check_x86(
        asm: &mut X86Assembler,
        control_ptr: Gpr,
        scratch: Gpr,
        deopt_patches: &mut Vec<usize>,
    ) {
        asm.mov_rm(scratch, control_ptr, 0);
        asm.test_rr(scratch, scratch);
        deopt_patches.push(asm.jcc_rel32(X86Cond::Ne));
    }

    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn finalize_compiled_code<F>(
        &mut self,
        asm: &mut ARM64Assembler,
        ip_to_word: &HashMap<usize, usize>,
        pending_patches: &[(usize, usize)],
        arity: usize,
        speculated_global_sym_id: Option<u32>,
        wrap_kind: F,
    ) -> Option<JITCompiledFunction>
    where
        F: FnOnce(*mut c_void) -> JITEntryKind,
    {
        for &(word_idx, target_ip) in pending_patches {
            let &target_word = ip_to_word.get(&target_ip)?;
            asm.patch_branch(word_idx, target_word);
        }
        let Some(buffer) = ARM64JITBuffer::new(&asm.words) else {
            self.cached_jit_available = Some(false);
            return None;
        };
        let ptr = buffer.pointer;
        self.compiled_count += 1;
        Some(JITCompiledFunction {
            _buffer: JITCodeBuffer::Arm64(buffer),
            kind: wrap_kind(ptr),
            arity,
            speculated_global_sym_id,
        })
    }

    #[cfg(feature = "jit")]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn finalize_compiled_code_x86<F>(
        &mut self,
        asm: &mut X86Assembler,
        ip_to_offset: &HashMap<usize, usize>,
        pending_patches: &[(usize, usize)],
        arity: usize,
        speculated_global_sym_id: Option<u32>,
        wrap_kind: F,
    ) -> Option<JITCompiledFunction>
    where
        F: FnOnce(*mut c_void) -> JITEntryKind,
    {
        for &(patch_offset, target_ip) in pending_patches {
            let &target_offset = ip_to_offset.get(&target_ip)?;
            asm.patch_rel32(patch_offset, target_offset);
        }
        let Some(buffer) = X86JITBuffer::new(&asm.bytes) else {
            self.cached_jit_available = Some(false);
            return None;
        };
        let ptr = buffer.pointer;
        self.compiled_count += 1;
        Some(JITCompiledFunction {
            _buffer: JITCodeBuffer::X86_64(buffer),
            kind: wrap_kind(ptr),
            arity,
            speculated_global_sym_id,
        })
    }
}
