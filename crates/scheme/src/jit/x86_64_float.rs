use std::collections::HashMap;

use crate::bytecode::{OpCode, Prototype};

use super::interface::{
    ARM64BaselineJIT, AbstractSlot, Float64Entry, JITCompiledFunction, JITEntryKind,
};
use super::x86_64_assembler::{C_ARG0, C_ARG1, Gpr, X86Assembler, X86Cond, Xmm};

impl ARM64BaselineJIT {
    /// Tier 2 x86-64 JIT compiler: unboxed IEEE-754 `f64` scalar SSE2 loops & recursion (`XMM0–XMM15`).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn compile_float64_x86(
        &mut self,
        prototype: &Prototype,
    ) -> Option<JITCompiledFunction> {
        let code = &prototype.chunk.code;
        let self_sym_id = prototype.global_self_symbol_id;
        let arity = prototype.arity;

        let mut stacks_at_ip: Vec<Option<Vec<AbstractSlot>>> = vec![None; code.len()];
        let mut worklist: Vec<usize> = vec![0];
        stacks_at_ip[0] = Some(Vec::new());
        let mut has_non_tail_recursive_call = false;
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
                    OpCode::LoadSmallInt => {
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
                        let c = prototype.chunk.constants[idx];
                        if !c.is_float() && !c.is_fixnum() {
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
                    OpCode::Add2 | OpCode::Sub2 | OpCode::Mul2 | OpCode::Div2 => {
                        if stk.len() < 2
                            || stk[stk.len() - 1] != AbstractSlot::Value
                            || stk[stk.len() - 2] != AbstractSlot::Value
                        {
                            return None;
                        }
                        stk.pop();
                        cur += 1;
                    }
                    OpCode::Lt2 | OpCode::Le2 | OpCode::Gt2 | OpCode::Ge2 | OpCode::NumEq2 => {
                        if cur + 1 >= code.len()
                            || code[cur + 1].opcode() != OpCode::JumpIfFalse
                            || stk.len() < 2
                            || stk[stk.len() - 1] != AbstractSlot::Value
                            || stk[stk.len() - 2] != AbstractSlot::Value
                        {
                            return None;
                        }
                        stk.truncate(stk.len() - 2);
                        let target = (cur + 2) as isize + code[cur + 1].signed_operand() as isize;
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
                            (cur + 2) as isize,
                            code.len(),
                            &stk,
                            &mut stacks_at_ip,
                            &mut worklist,
                        ) {
                            return None;
                        }
                        cur = code.len();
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
                    OpCode::SelfCall => {
                        if instr.operand() as usize != arity || stk.len() < arity {
                            return None;
                        }
                        for i in 0..arity {
                            if stk[stk.len() - 1 - i] != AbstractSlot::Value {
                                return None;
                            }
                        }
                        has_non_tail_recursive_call = true;
                        stk.truncate(stk.len() - arity);
                        stk.push(AbstractSlot::Value);
                        cur += 1;
                    }
                    OpCode::Call => {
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
                        has_non_tail_recursive_call = true;
                        stk.truncate(stk.len() - (arity + 1));
                        stk.push(AbstractSlot::Value);
                        cur += 1;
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

        let arg_fp_regs = [Xmm::Xmm0, Xmm::Xmm1, Xmm::Xmm2, Xmm::Xmm3];
        let saved_fp_regs = [Xmm::Xmm6, Xmm::Xmm7, Xmm::Xmm8, Xmm::Xmm9];
        let param_fp_regs = if has_non_tail_recursive_call {
            saved_fp_regs
        } else {
            arg_fp_regs
        };
        let expr_fp_regs = [
            Xmm::Xmm10,
            Xmm::Xmm11,
            Xmm::Xmm12,
            Xmm::Xmm13,
            Xmm::Xmm14,
            Xmm::Xmm15,
        ];
        let win64_callee_xmms = [
            Xmm::Xmm6,
            Xmm::Xmm7,
            Xmm::Xmm8,
            Xmm::Xmm9,
            Xmm::Xmm10,
            Xmm::Xmm11,
            Xmm::Xmm12,
            Xmm::Xmm13,
            Xmm::Xmm14,
            Xmm::Xmm15,
        ];
        let control_ptr_reg = Gpr::R15;
        let scratch = Gpr::R11;

        let mut asm = X86Assembler::new();
        let internal_entry_offset: usize;
        let mut deopt_patches: Vec<usize> = Vec::new();

        // Outer entry saves R15 (1 push = 8B -> 16B aligned) and on Windows also saves XMM6..XMM15 (80B).
        let emit_outer_epilogue = |asm: &mut X86Assembler| {
            if cfg!(windows) {
                for (i, &x) in win64_callee_xmms.iter().enumerate() {
                    asm.movsd_rm(x, Gpr::Rsp, (i * 8) as i32);
                }
                asm.add_rsp_imm(80);
            }
            asm.pop(control_ptr_reg);
            asm.ret();
        };

        let emit_internal_epilogue = |asm: &mut X86Assembler| {
            for (i, &x) in saved_fp_regs.iter().enumerate().take(arity) {
                asm.movsd_rm(x, Gpr::Rsp, (i * 8) as i32);
            }
            asm.add_rsp_imm(80);
            asm.pop(Gpr::Rbp);
            asm.ret();
        };

        asm.push(control_ptr_reg);
        if cfg!(windows) {
            asm.sub_rsp_imm(80);
            for (i, &x) in win64_callee_xmms.iter().enumerate() {
                asm.movsd_mr(Gpr::Rsp, (i * 8) as i32, x);
            }
        }
        asm.mov_rr(control_ptr_reg, C_ARG1);
        asm.mov_rr(scratch, C_ARG0);

        let loop_body_offset = if has_non_tail_recursive_call {
            for (i, &reg) in arg_fp_regs.iter().enumerate().take(arity) {
                asm.movsd_rm(reg, scratch, (i * 8) as i32);
            }
            let call_patch = asm.call_rel32();
            emit_outer_epilogue(&mut asm);

            internal_entry_offset = asm.current_offset();
            asm.patch_rel32(call_patch, internal_entry_offset);

            // Internal frame: push rbp (8B) + 80B (4 param saves + 6 expr spills) + 8B ret = 96B (16B aligned).
            asm.push(Gpr::Rbp);
            asm.sub_rsp_imm(80);
            for (i, &x) in saved_fp_regs.iter().enumerate().take(arity) {
                asm.movsd_mr(Gpr::Rsp, (i * 8) as i32, x);
                asm.movsd_rr(x, arg_fp_regs[i]);
            }
            Self::emit_depth_enter_x86(
                &mut asm,
                control_ptr_reg,
                scratch,
                Gpr::R10,
                &mut deopt_patches,
            );
            asm.current_offset()
        } else {
            for (i, &reg) in arg_fp_regs.iter().enumerate().take(arity) {
                asm.movsd_rm(reg, scratch, (i * 8) as i32);
            }
            internal_entry_offset = asm.current_offset();
            internal_entry_offset
        };

        let mut ip_to_offset: HashMap<usize, usize> = HashMap::new();
        let mut pending_patches: Vec<(usize, usize)> = Vec::new();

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

            if matches!(
                op,
                OpCode::Lt2 | OpCode::Le2 | OpCode::Gt2 | OpCode::Ge2 | OpCode::NumEq2
            ) && ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
            {
                let lhs = expr_fp_regs[depth - 2];
                let rhs = expr_fp_regs[depth - 1];
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                // IEEE-754 NaN-safe branch-if-false using `ucomisd`:
                match op {
                    OpCode::Lt2 => {
                        // a < b  <=>  b > a (CF=0 && ZF=0); false (incl. NaN) => jbe
                        asm.ucomisd(rhs, lhs);
                        pending_patches.push((asm.jcc_rel32(X86Cond::BelowEq), target_ip));
                    }
                    OpCode::Le2 => {
                        // a <= b <=> b >= a (CF=0); false (incl. NaN) => jb
                        asm.ucomisd(rhs, lhs);
                        pending_patches.push((asm.jcc_rel32(X86Cond::Below), target_ip));
                    }
                    OpCode::Gt2 => {
                        // a > b (CF=0 && ZF=0); false (incl. NaN) => jbe
                        asm.ucomisd(lhs, rhs);
                        pending_patches.push((asm.jcc_rel32(X86Cond::BelowEq), target_ip));
                    }
                    OpCode::Ge2 => {
                        // a >= b (CF=0); false (incl. NaN) => jb
                        asm.ucomisd(lhs, rhs);
                        pending_patches.push((asm.jcc_rel32(X86Cond::Below), target_ip));
                    }
                    OpCode::NumEq2 => {
                        // a == b (ZF=1 && PF=0); false if PF=1 (NaN) OR ZF=0
                        asm.ucomisd(lhs, rhs);
                        pending_patches.push((asm.jcc_rel32(X86Cond::Parity), target_ip));
                        pending_patches.push((asm.jcc_rel32(X86Cond::Ne), target_ip));
                    }
                    _ => unreachable!(),
                }
                active_stack.truncate(active_stack.len() - 2);
                ip += 2;
                continue;
            }

            match op {
                OpCode::GetLocal => {
                    asm.movsd_rr(expr_fp_regs[depth], param_fp_regs[instr.operand() as usize]);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadSmallInt => {
                    asm.mov_imm64(scratch, (instr.signed_operand() as f64).to_bits());
                    asm.movq_xmm_gpr(expr_fp_regs[depth], scratch);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadConst => {
                    let c = prototype.chunk.constants[instr.operand() as usize];
                    let d = c
                        .as_float()
                        .unwrap_or_else(|| c.as_fixnum().unwrap() as f64);
                    asm.mov_imm64(scratch, d.to_bits());
                    asm.movq_xmm_gpr(expr_fp_regs[depth], scratch);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::GetGlobal => {
                    active_stack.push(AbstractSlot::SelfCallee);
                    ip += 1;
                }
                OpCode::Add2 => {
                    asm.addsd(expr_fp_regs[depth - 2], expr_fp_regs[depth - 1]);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Sub2 => {
                    asm.subsd(expr_fp_regs[depth - 2], expr_fp_regs[depth - 1]);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Mul2 => {
                    asm.mulsd(expr_fp_regs[depth - 2], expr_fp_regs[depth - 1]);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Div2 => {
                    // Match interpreter semantics: deoptimize on division by +0.0 or -0.0
                    // (both have `(bits << 1) == 0`, whereas all other finite/inf/NaN values do not).
                    asm.movq_gpr_xmm(scratch, expr_fp_regs[depth - 1]);
                    asm.shl_imm(scratch, 1);
                    asm.test_rr(scratch, scratch);
                    deopt_patches.push(asm.jcc_rel32(X86Cond::Eq));
                    asm.divsd(expr_fp_regs[depth - 2], expr_fp_regs[depth - 1]);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Jump => {
                    let target_ip = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    pending_patches.push((asm.jmp_rel32(), target_ip));
                    reachable = false;
                    ip += 1;
                }
                OpCode::SelfTailCall | OpCode::TailCall => {
                    Self::emit_cancel_check_x86(
                        &mut asm,
                        control_ptr_reg,
                        scratch,
                        &mut deopt_patches,
                    );
                    let arg_base = depth - arity;
                    for i in 0..arity {
                        asm.movsd_rr(param_fp_regs[i], expr_fp_regs[arg_base + i]);
                    }
                    let patch = asm.jmp_rel32();
                    asm.patch_rel32(patch, loop_body_offset);
                    reachable = false;
                    ip += 1;
                }
                OpCode::SelfCall | OpCode::Call => {
                    Self::emit_cancel_check_x86(
                        &mut asm,
                        control_ptr_reg,
                        scratch,
                        &mut deopt_patches,
                    );
                    let live_below = depth - arity;
                    for (i, &reg) in expr_fp_regs.iter().enumerate().take(live_below) {
                        asm.movsd_mr(Gpr::Rsp, (32 + i * 8) as i32, reg);
                    }
                    for i in 0..arity {
                        asm.movsd_rr(arg_fp_regs[i], expr_fp_regs[live_below + i]);
                    }
                    let call_patch = asm.call_rel32();
                    asm.patch_rel32(call_patch, internal_entry_offset);
                    Self::emit_deopt_check_x86(
                        &mut asm,
                        control_ptr_reg,
                        scratch,
                        &mut deopt_patches,
                    );
                    for (i, &reg) in expr_fp_regs.iter().enumerate().take(live_below) {
                        asm.movsd_rm(reg, Gpr::Rsp, (32 + i * 8) as i32);
                    }
                    asm.movsd_rr(expr_fp_regs[live_below], Xmm::Xmm0);
                    let pop_count = if op == OpCode::Call { arity + 1 } else { arity };
                    active_stack.truncate(active_stack.len() - pop_count);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::ReturnVal => {
                    asm.movsd_rr(Xmm::Xmm0, expr_fp_regs[0]);
                    if has_non_tail_recursive_call {
                        Self::emit_depth_leave_x86(&mut asm, control_ptr_reg, scratch, Gpr::R10);
                        emit_internal_epilogue(&mut asm);
                    } else {
                        emit_outer_epilogue(&mut asm);
                    }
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
            asm.mov_imm64(scratch, 1);
            asm.mov_mr(control_ptr_reg, 0, scratch);
            if has_non_tail_recursive_call {
                emit_internal_epilogue(&mut asm);
            } else {
                emit_outer_epilogue(&mut asm);
            }
        }

        self.finalize_compiled_code_x86(
            &mut asm,
            &ip_to_offset,
            &pending_patches,
            arity,
            if uses_global_self { self_sym_id } else { None },
            |ptr| {
                // SAFETY: `ptr` points to the verified x86-64 Float64Entry prologue in RX JIT memory.
                let entry: Float64Entry = unsafe { std::mem::transmute(ptr) };
                JITEntryKind::Float64(entry)
            },
        )
    }
}
