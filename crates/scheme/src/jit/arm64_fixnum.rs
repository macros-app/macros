use std::collections::HashMap;

use crate::bytecode::{OpCode, Prototype};

use super::arm64_assembler::{ARM64Assembler, Condition, Reg};
use super::interface::{
    ARM64BaselineJIT, AbstractSlot, FixnumEntry, JITCompiledFunction, JITEntryKind,
};

impl ARM64BaselineJIT {
    /// Tier 1 ARM64 JIT compiler: unboxed 64-bit integer loops & recursion with exact
    /// signed overflow detection (`ADDS`/`SUBS`/`SMULH`) that deoptimizes cleanly to `BigInt`.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn compile_fixnum(&mut self, prototype: &Prototype) -> Option<JITCompiledFunction> {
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
                match instr.opcode() {
                    OpCode::GetLocal => {
                        if (instr.operand() as usize) >= arity || Self::value_slot_count(&stk) >= 6
                        {
                            return None;
                        }
                        stk.push(AbstractSlot::Value);
                        cur += 1;
                    }
                    OpCode::LoadSmallInt => {
                        if Self::value_slot_count(&stk) >= 6 {
                            return None;
                        }
                        stk.push(AbstractSlot::Value);
                        cur += 1;
                    }
                    OpCode::LoadConst => {
                        let idx = instr.operand() as usize;
                        if idx >= prototype.chunk.constants.len()
                            || !prototype.chunk.constants[idx].is_fixnum()
                            || Self::value_slot_count(&stk) >= 6
                        {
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
                    OpCode::Add2 | OpCode::Sub2 | OpCode::Mul2 => {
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
                        // Require comparisons to fuse directly with `JumpIfFalse` so Scheme
                        // truthiness (`0` is truthy) and `#t`/`#f` return types remain exact.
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

        let expr_regs = [Reg::X9, Reg::X10, Reg::X11, Reg::X12, Reg::X13, Reg::X14];
        let arg_in_regs = [Reg::X0, Reg::X1, Reg::X2, Reg::X3];
        let saved_param_regs = [Reg::X19, Reg::X20, Reg::X21, Reg::X22];
        let param_regs = if has_non_tail_recursive_call {
            saved_param_regs
        } else {
            arg_in_regs
        };
        let deopt_ptr_reg = Reg::X15;

        let mut asm = ARM64Assembler::new();
        let internal_entry_word: usize;
        let mut deopt_patches: Vec<usize> = Vec::new();

        asm.mov(deopt_ptr_reg, Reg::X1);

        let loop_body_word = if has_non_tail_recursive_call {
            asm.stp_pre_index(Reg::X29, Reg::X30, Reg::SpOrZr, -16);
            for i in (0..arity).rev() {
                asm.ldr(arg_in_regs[i], Reg::X0, (i * 8) as u16);
            }
            let call_internal_patch = asm.bl(0);
            asm.ldp_post_index(Reg::X29, Reg::X30, Reg::SpOrZr, 16);
            asm.ret();

            internal_entry_word = asm.current_word_index();
            asm.patch_branch(call_internal_patch, internal_entry_word);

            asm.stp_pre_index(Reg::X29, Reg::X30, Reg::SpOrZr, -96);
            asm.stp_offset(Reg::X19, Reg::X20, Reg::SpOrZr, 16);
            asm.stp_offset(Reg::X21, Reg::X22, Reg::SpOrZr, 32);
            for i in 0..arity {
                asm.mov(saved_param_regs[i], arg_in_regs[i]);
            }
            Self::emit_depth_enter_arm64(&mut asm, deopt_ptr_reg, &mut deopt_patches);
            asm.current_word_index()
        } else {
            for i in (0..arity).rev() {
                asm.ldr(arg_in_regs[i], Reg::X0, (i * 8) as u16);
            }
            internal_entry_word = asm.current_word_index();
            internal_entry_word
        };

        let mut ip_to_word: HashMap<usize, usize> = HashMap::new();
        let mut pending_patches: Vec<(usize, usize)> = Vec::new();

        let emit_epilogue = |asm: &mut ARM64Assembler, reg: Reg, restore_depth: bool| {
            asm.mov(Reg::X0, reg);
            if has_non_tail_recursive_call {
                if restore_depth {
                    Self::emit_depth_leave_arm64(asm, deopt_ptr_reg);
                }
                asm.ldp_offset(Reg::X21, Reg::X22, Reg::SpOrZr, 32);
                asm.ldp_offset(Reg::X19, Reg::X20, Reg::SpOrZr, 16);
                asm.ldp_post_index(Reg::X29, Reg::X30, Reg::SpOrZr, 96);
            }
            asm.ret();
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

            ip_to_word.insert(ip, asm.current_word_index());
            let instr = code[ip];
            let op = instr.opcode();
            let reg_depth = Self::value_slot_count(&active_stack);

            if ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
                && let Some(cond) = Self::int_comparison_condition(op)
            {
                asm.cmp(expr_regs[reg_depth - 2], expr_regs[reg_depth - 1]);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.b_cond(cond.inverted(), 0), target_ip));
                active_stack.truncate(active_stack.len() - 2);
                ip += 2;
                continue;
            }

            match op {
                OpCode::GetLocal => {
                    asm.mov(expr_regs[reg_depth], param_regs[instr.operand() as usize]);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadSmallInt => {
                    asm.mov_imm64(expr_regs[reg_depth], instr.signed_operand() as i64 as u64);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadConst => {
                    let n = prototype.chunk.constants[instr.operand() as usize]
                        .as_fixnum()
                        .unwrap();
                    asm.mov_imm64(expr_regs[reg_depth], n as u64);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::GetGlobal => {
                    active_stack.push(AbstractSlot::SelfCallee);
                    ip += 1;
                }
                OpCode::Add2 => {
                    asm.adds(
                        expr_regs[reg_depth - 2],
                        expr_regs[reg_depth - 2],
                        expr_regs[reg_depth - 1],
                    );
                    deopt_patches.push(asm.b_cond(Condition::Vs, 0));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Sub2 => {
                    asm.subs(
                        expr_regs[reg_depth - 2],
                        expr_regs[reg_depth - 2],
                        expr_regs[reg_depth - 1],
                    );
                    deopt_patches.push(asm.b_cond(Condition::Vs, 0));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Mul2 => {
                    let lhs = expr_regs[reg_depth - 2];
                    let rhs = expr_regs[reg_depth - 1];
                    asm.smulh(Reg::X16, lhs, rhs);
                    asm.mul(lhs, lhs, rhs);
                    asm.asr_imm(Reg::X17, lhs, 63);
                    asm.cmp(Reg::X16, Reg::X17);
                    deopt_patches.push(asm.b_cond(Condition::Ne, 0));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Jump => {
                    let target_ip = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    pending_patches.push((asm.b(0), target_ip));
                    reachable = false;
                    ip += 1;
                }
                OpCode::SelfTailCall | OpCode::TailCall => {
                    Self::emit_cancel_check(&mut asm, deopt_ptr_reg, Reg::X16, &mut deopt_patches);
                    let arg_base = reg_depth - arity;
                    for i in 0..arity {
                        asm.mov(param_regs[i], expr_regs[arg_base + i]);
                    }
                    let delta =
                        (loop_body_word as isize - asm.current_word_index() as isize) as i32;
                    asm.b(delta);
                    reachable = false;
                    ip += 1;
                }
                OpCode::SelfCall | OpCode::Call => {
                    Self::emit_cancel_check(&mut asm, deopt_ptr_reg, Reg::X16, &mut deopt_patches);
                    let live_below = reg_depth - arity;
                    for (i, &reg) in expr_regs.iter().enumerate().take(live_below) {
                        asm.str(reg, Reg::SpOrZr, (48 + i * 8) as u16);
                    }
                    for i in 0..arity {
                        asm.mov(arg_in_regs[i], expr_regs[live_below + i]);
                    }
                    let delta =
                        (internal_entry_word as isize - asm.current_word_index() as isize) as i32;
                    asm.bl(delta);
                    Self::emit_deopt_check_arm64(&mut asm, deopt_ptr_reg, &mut deopt_patches);
                    for (i, &reg) in expr_regs.iter().enumerate().take(live_below) {
                        asm.ldr(reg, Reg::SpOrZr, (48 + i * 8) as u16);
                    }
                    asm.mov(expr_regs[live_below], Reg::X0);
                    let pop_count = if op == OpCode::Call { arity + 1 } else { arity };
                    active_stack.truncate(active_stack.len() - pop_count);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::ReturnVal => {
                    emit_epilogue(&mut asm, expr_regs[0], true);
                    reachable = false;
                    ip += 1;
                }
                _ => return None,
            }
        }

        if !deopt_patches.is_empty() {
            let deopt_word = asm.current_word_index();
            for p in deopt_patches {
                asm.patch_branch(p, deopt_word);
            }
            asm.movz(Reg::X16, 1, 0);
            asm.str(Reg::X16, deopt_ptr_reg, 0);
            emit_epilogue(&mut asm, Reg::X16, false);
        }

        self.finalize_compiled_code(
            &mut asm,
            &ip_to_word,
            &pending_patches,
            arity,
            if uses_global_self { self_sym_id } else { None },
            |ptr| {
                // SAFETY: `ptr` points to the verified AArch64 FixnumEntry prologue in `MAP_JIT` memory.
                let entry: FixnumEntry = unsafe { std::mem::transmute(ptr) };
                JITEntryKind::Fixnum(entry)
            },
        )
    }
}
