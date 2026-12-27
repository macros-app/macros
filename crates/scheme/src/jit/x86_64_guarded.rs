use std::collections::HashMap;

use crate::bytecode::{OpCode, Prototype};
use crate::value::{HeapObjectKind, Value};

use super::interface::{
    ARM64BaselineJIT, AbstractSlot, GuardedValueEntry, JITCompiledFunction, JITEntryKind,
};
use super::x86_64_assembler::{C_ARG0, C_ARG1, C_ARG2, Gpr, X86Assembler, X86Cond};

impl ARM64BaselineJIT {
    /// Tier 3 x86-64 JIT compiler: inline-guarded NaN-boxed `Value` loops with zero-call
    /// `car`/`cdr`/`null?`/`pair?`/`not`/`eq?` loads from `Heap.pair_cells`, checked 48-bit
    /// fixnum math, and sound deoptimization back to the bytecode VM.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn compile_guarded_value_x86(
        &mut self,
        prototype: &Prototype,
    ) -> Option<JITCompiledFunction> {
        let code = &prototype.chunk.code;
        let self_sym_id = prototype.global_self_symbol_id;
        let arity = prototype.arity;

        let mut stacks_at_ip: Vec<Option<Vec<AbstractSlot>>> = vec![None; code.len()];
        let mut worklist: Vec<usize> = vec![0];
        stacks_at_ip[0] = Some(Vec::new());
        let mut uses_global_self = false;

        while let Some(ip) = worklist.pop() {
            let mut stk = stacks_at_ip[ip].clone()?;
            let mut cur = ip;
            while cur < code.len() {
                let instr = code[cur];
                let vcount = Self::value_slot_count(&stk);
                match instr.opcode() {
                    OpCode::GetLocal => {
                        if (instr.operand() as usize) >= arity || vcount >= 6 {
                            return None;
                        }
                        stk.push(AbstractSlot::Value);
                        cur += 1;
                    }
                    OpCode::LoadSmallInt
                    | OpCode::LoadNil
                    | OpCode::LoadTrue
                    | OpCode::LoadFalse
                    | OpCode::LoadVoid => {
                        if vcount >= 6 {
                            return None;
                        }
                        stk.push(AbstractSlot::Value);
                        cur += 1;
                    }
                    OpCode::LoadConst => {
                        let idx = instr.operand() as usize;
                        if idx >= prototype.chunk.constants.len() || vcount >= 6 {
                            return None;
                        }
                        stk.push(AbstractSlot::Value);
                        cur += 1;
                    }
                    OpCode::GetGlobal => {
                        if self_sym_id != Some(instr.operand()) || stk.len() >= 8 {
                            return None;
                        }
                        uses_global_self = true;
                        stk.push(AbstractSlot::SelfCallee);
                        cur += 1;
                    }
                    OpCode::Car | OpCode::Cdr | OpCode::IsNull | OpCode::IsPair | OpCode::NotOp => {
                        if stk.last() != Some(&AbstractSlot::Value) {
                            return None;
                        }
                        cur += 1;
                    }
                    OpCode::Add2
                    | OpCode::Sub2
                    | OpCode::Lt2
                    | OpCode::Le2
                    | OpCode::Gt2
                    | OpCode::Ge2
                    | OpCode::NumEq2
                    | OpCode::Eq => {
                        if stk.len() < 2
                            || stk[stk.len() - 1] != AbstractSlot::Value
                            || stk[stk.len() - 2] != AbstractSlot::Value
                        {
                            return None;
                        }
                        stk.pop();
                        cur += 1;
                    }
                    OpCode::Jump => {
                        let target = cur as isize + 1 + instr.signed_operand() as isize;
                        if !Self::record_branch_target(
                            target,
                            code.len(),
                            &stk,
                            &mut stacks_at_ip,
                            &mut worklist,
                        ) {
                            return None;
                        }
                        cur = code.len();
                    }
                    OpCode::JumpIfFalse => {
                        if stk.pop() != Some(AbstractSlot::Value) {
                            return None;
                        }
                        let target = cur as isize + 1 + instr.signed_operand() as isize;
                        if !Self::record_branch_target(
                            target,
                            code.len(),
                            &stk,
                            &mut stacks_at_ip,
                            &mut worklist,
                        ) {
                            return None;
                        }
                        if !Self::record_branch_target(
                            cur as isize + 1,
                            code.len(),
                            &stk,
                            &mut stacks_at_ip,
                            &mut worklist,
                        ) {
                            return None;
                        }
                        cur = code.len();
                    }
                    OpCode::SelfTailCall => {
                        if instr.operand() as usize != arity || stk.len() < arity {
                            return None;
                        }
                        for i in 0..arity {
                            if stk[stk.len() - 1 - i] != AbstractSlot::Value {
                                return None;
                            }
                        }
                        cur = code.len();
                    }
                    OpCode::TailCall => {
                        if instr.operand() as usize != arity || stk.len() < arity + 1 {
                            return None;
                        }
                        let cpos = stk.len() - arity - 1;
                        if stk[cpos] != AbstractSlot::SelfCallee {
                            return None;
                        }
                        for i in 0..arity {
                            if stk[cpos + 1 + i] != AbstractSlot::Value {
                                return None;
                            }
                        }
                        cur = code.len();
                    }
                    OpCode::ReturnVal => {
                        if stk.len() != 1 || stk[0] != AbstractSlot::Value {
                            return None;
                        }
                        cur = code.len();
                    }
                    _ => return None,
                }
            }
        }

        // Complete zero-spill 16-register allocation (callee-saved regs preserved for both SysV & Win64):
        let param_regs = [Gpr::Rbx, Gpr::R12, Gpr::R13, Gpr::R14];
        let expr_regs = [Gpr::Rax, Gpr::Rcx, Gpr::Rdx, Gpr::R8, Gpr::R9, Gpr::R10];
        let pair_base_reg = Gpr::R15;
        let deopt_ptr_reg = Gpr::Rbp;
        let tmp0 = Gpr::R11;
        let tmp1 = Gpr::Rdi;
        let tmp2 = Gpr::Rsi;

        let pair_tag_high: u64 = (Value::TAG_HEAP >> 32) | (HeapObjectKind::Pair as u64);
        let fix_tag_high: i32 = 0xFFFA;

        let mut asm = X86Assembler::new();
        // Save all callee-saved registers (plus Rdi/Rsi for Win64 ABI safety).
        asm.push(Gpr::Rbx);
        asm.push(Gpr::R12);
        asm.push(Gpr::R13);
        asm.push(Gpr::R14);
        asm.push(Gpr::R15);
        asm.push(Gpr::Rbp);
        asm.push(Gpr::Rdi);
        asm.push(Gpr::Rsi);

        // `tmp0` (R11), `pair_base_reg` (R15), `deopt_ptr_reg` (Rbp) are disjoint from C_ARG0..2 on both SysV and Win64.
        asm.mov_rr(tmp0, C_ARG0);
        asm.mov_rr(pair_base_reg, C_ARG1);
        asm.mov_rr(deopt_ptr_reg, C_ARG2);
        for (i, &dst) in param_regs.iter().enumerate().take(arity) {
            asm.mov_rm(dst, tmp0, (i * 8) as i32);
        }

        let loop_body_offset = asm.current_offset();
        let mut ip_to_offset: HashMap<usize, usize> = HashMap::new();
        let mut pending_patches: Vec<(usize, usize)> = Vec::new();
        let mut deopt_patches: Vec<usize> = Vec::new();

        let emit_epilogue = |asm: &mut X86Assembler, ret_reg: Gpr| {
            asm.mov_rr(Gpr::Rax, ret_reg);
            asm.pop(Gpr::Rsi);
            asm.pop(Gpr::Rdi);
            asm.pop(Gpr::Rbp);
            asm.pop(Gpr::R15);
            asm.pop(Gpr::R14);
            asm.pop(Gpr::R13);
            asm.pop(Gpr::R12);
            asm.pop(Gpr::Rbx);
            asm.ret();
        };

        let emit_pair_guard = |asm: &mut X86Assembler, reg: Gpr, deopts: &mut Vec<usize>| {
            asm.mov_rr(tmp0, reg);
            asm.shr_imm(tmp0, 32);
            asm.mov_imm64(tmp1, pair_tag_high);
            asm.cmp_rr(tmp0, tmp1);
            deopts.push(asm.jcc_rel32(X86Cond::Ne));
        };

        let emit_fixnum_unbox =
            |asm: &mut X86Assembler, src: Gpr, dst: Gpr, deopts: &mut Vec<usize>| {
                asm.mov_rr(tmp2, src);
                asm.shr_imm(tmp2, 48);
                asm.cmp_ri32(tmp2, fix_tag_high);
                deopts.push(asm.jcc_rel32(X86Cond::Ne));
                asm.mov_rr(dst, src);
                asm.shl_imm(dst, 16);
                asm.sar_imm(dst, 16);
            };

        let emit_select_bool = |asm: &mut X86Assembler, dst: Gpr, cond: X86Cond| {
            // `mov_imm64` does not affect flags set by the preceding `cmp`.
            asm.mov_imm64(tmp2, Value::FALSE.raw_bits);
            asm.mov_imm64(tmp1, Value::TRUE.raw_bits);
            asm.cmovcc(tmp2, tmp1, cond);
            asm.mov_rr(dst, tmp2);
        };

        let mut ip = 0usize;
        let mut active_stack: Vec<AbstractSlot> = Vec::new();
        let mut reachable = true;

        while ip < code.len() {
            if let Some(joined) = &stacks_at_ip[ip] {
                active_stack = joined.clone();
                reachable = true;
            } else if !reachable {
                ip += 1;
                continue;
            }

            ip_to_offset.insert(ip, asm.current_offset());
            let instr = code[ip];
            let op = instr.opcode();
            let depth = Self::value_slot_count(&active_stack);

            if op == OpCode::IsNull
                && ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
            {
                asm.mov_imm64(tmp0, Value::NIL.raw_bits);
                asm.cmp_rr(expr_regs[depth - 1], tmp0);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.jcc_rel32(X86Cond::Ne), target_ip));
                active_stack.pop();
                ip += 2;
                continue;
            }

            if op == OpCode::IsPair
                && ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
            {
                asm.mov_rr(tmp0, expr_regs[depth - 1]);
                asm.shr_imm(tmp0, 32);
                asm.mov_imm64(tmp1, pair_tag_high);
                asm.cmp_rr(tmp0, tmp1);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.jcc_rel32(X86Cond::Ne), target_ip));
                active_stack.pop();
                ip += 2;
                continue;
            }

            if ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
                && let Some(cond) = Self::x86_int_comparison_condition(op)
            {
                emit_fixnum_unbox(&mut asm, expr_regs[depth - 2], tmp0, &mut deopt_patches);
                emit_fixnum_unbox(&mut asm, expr_regs[depth - 1], tmp1, &mut deopt_patches);
                asm.cmp_rr(tmp0, tmp1);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.jcc_rel32(cond.inverted()), target_ip));
                active_stack.truncate(active_stack.len() - 2);
                ip += 2;
                continue;
            }

            match op {
                OpCode::GetLocal => {
                    asm.mov_rr(expr_regs[depth], param_regs[instr.operand() as usize]);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadSmallInt => {
                    asm.mov_imm64(
                        expr_regs[depth],
                        Value::from_fixnum_unchecked(instr.signed_operand() as i64).raw_bits,
                    );
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadNil => {
                    asm.mov_imm64(expr_regs[depth], Value::NIL.raw_bits);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadTrue => {
                    asm.mov_imm64(expr_regs[depth], Value::TRUE.raw_bits);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadFalse => {
                    asm.mov_imm64(expr_regs[depth], Value::FALSE.raw_bits);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadVoid => {
                    asm.mov_imm64(expr_regs[depth], Value::VOID.raw_bits);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadConst => {
                    asm.mov_imm64(
                        expr_regs[depth],
                        prototype.chunk.constants[instr.operand() as usize].raw_bits,
                    );
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::GetGlobal => {
                    active_stack.push(AbstractSlot::SelfCallee);
                    ip += 1;
                }
                OpCode::Car | OpCode::Cdr => {
                    let reg = expr_regs[depth - 1];
                    emit_pair_guard(&mut asm, reg, &mut deopt_patches);
                    asm.mov_zext32(tmp0, reg);
                    asm.shl_imm(tmp0, 4);
                    asm.add_rr(tmp0, pair_base_reg);
                    asm.mov_rm(reg, tmp0, if op == OpCode::Car { 0 } else { 8 });
                    ip += 1;
                }
                OpCode::IsNull => {
                    let reg = expr_regs[depth - 1];
                    asm.mov_imm64(tmp0, Value::NIL.raw_bits);
                    asm.cmp_rr(reg, tmp0);
                    emit_select_bool(&mut asm, reg, X86Cond::Eq);
                    ip += 1;
                }
                OpCode::IsPair => {
                    let reg = expr_regs[depth - 1];
                    asm.mov_rr(tmp0, reg);
                    asm.shr_imm(tmp0, 32);
                    asm.mov_imm64(tmp1, pair_tag_high);
                    asm.cmp_rr(tmp0, tmp1);
                    emit_select_bool(&mut asm, reg, X86Cond::Eq);
                    ip += 1;
                }
                OpCode::NotOp => {
                    let reg = expr_regs[depth - 1];
                    asm.mov_imm64(tmp0, Value::FALSE.raw_bits);
                    asm.cmp_rr(reg, tmp0);
                    emit_select_bool(&mut asm, reg, X86Cond::Eq);
                    ip += 1;
                }
                OpCode::Eq => {
                    asm.cmp_rr(expr_regs[depth - 2], expr_regs[depth - 1]);
                    emit_select_bool(&mut asm, expr_regs[depth - 2], X86Cond::Eq);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Add2 | OpCode::Sub2 => {
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 2], tmp0, &mut deopt_patches);
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 1], tmp1, &mut deopt_patches);
                    if op == OpCode::Add2 {
                        asm.add_rr(tmp0, tmp1);
                    } else {
                        asm.sub_rr(tmp0, tmp1);
                    }
                    // Verify signed 48-bit range: sign-extend low 48 bits and compare.
                    asm.mov_rr(tmp1, tmp0);
                    asm.shl_imm(tmp1, 16);
                    asm.sar_imm(tmp1, 16);
                    asm.cmp_rr(tmp0, tmp1);
                    deopt_patches.push(asm.jcc_rel32(X86Cond::Ne));
                    // Re-box as NaN-boxed 48-bit fixnum.
                    asm.shl_imm(tmp0, 16);
                    asm.shr_imm(tmp0, 16);
                    asm.mov_imm64(tmp1, Value::TAG_FIXNUM);
                    asm.or_rr(tmp0, tmp1);
                    asm.mov_rr(expr_regs[depth - 2], tmp0);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Lt2 | OpCode::Le2 | OpCode::Gt2 | OpCode::Ge2 | OpCode::NumEq2 => {
                    let cond = Self::x86_int_comparison_condition(op).unwrap();
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 2], tmp0, &mut deopt_patches);
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 1], tmp1, &mut deopt_patches);
                    asm.cmp_rr(tmp0, tmp1);
                    emit_select_bool(&mut asm, expr_regs[depth - 2], cond);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Jump => {
                    let target_ip = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    pending_patches.push((asm.jmp_rel32(), target_ip));
                    reachable = false;
                    ip += 1;
                }
                OpCode::JumpIfFalse => {
                    asm.mov_imm64(tmp0, Value::FALSE.raw_bits);
                    asm.cmp_rr(expr_regs[depth - 1], tmp0);
                    let target_ip = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    pending_patches.push((asm.jcc_rel32(X86Cond::Eq), target_ip));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::SelfTailCall | OpCode::TailCall => {
                    Self::emit_cancel_check_x86(&mut asm, deopt_ptr_reg, tmp0, &mut deopt_patches);
                    let arg_base = depth - arity;
                    for i in 0..arity {
                        asm.mov_rr(param_regs[i], expr_regs[arg_base + i]);
                    }
                    let patch = asm.jmp_rel32();
                    asm.patch_rel32(patch, loop_body_offset);
                    reachable = false;
                    ip += 1;
                }
                OpCode::ReturnVal => {
                    emit_epilogue(&mut asm, expr_regs[0]);
                    reachable = false;
                    ip += 1;
                }
                _ => return None,
            }
        }

        if !deopt_patches.is_empty() {
            let deopt_offset = asm.current_offset();
            for p in deopt_patches {
                asm.patch_rel32(p, deopt_offset);
            }
            asm.mov_imm64(tmp0, 1);
            asm.mov_mr(deopt_ptr_reg, 0, tmp0);
            asm.mov_imm64(tmp0, Value::FALSE.raw_bits);
            emit_epilogue(&mut asm, tmp0);
        }

        self.finalize_compiled_code_x86(
            &mut asm,
            &ip_to_offset,
            &pending_patches,
            arity,
            if uses_global_self { self_sym_id } else { None },
            |ptr| {
                // SAFETY: `ptr` points to the verified x86-64 GuardedValueEntry prologue in RX JIT memory.
                let entry: GuardedValueEntry = unsafe { std::mem::transmute(ptr) };
                JITEntryKind::GuardedValue(entry)
            },
        )
    }
}
