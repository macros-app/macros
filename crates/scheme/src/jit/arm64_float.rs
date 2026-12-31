use std::collections::HashMap;

use crate::bytecode::{OpCode, Prototype};

use super::arm64_assembler::{ARM64Assembler, Condition, FPReg, Reg};
use super::interface::{
    ARM64BaselineJIT, AbstractSlot, Float64Entry, JITCompiledFunction, JITEntryKind,
};
use super::verify::{VerifiedNumericCfg, verify_float64};

impl ARM64BaselineJIT {
    /// Tier 2 ARM64 JIT compiler: unboxed IEEE-754 `f64` scalar FP loops & recursion (`D0–D19`).
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn compile_float64(&mut self, prototype: &Prototype) -> Option<JITCompiledFunction> {
        let code = &prototype.chunk.code;
        let self_sym_id = prototype.global_self_symbol_id;
        let arity = prototype.arity;
        let VerifiedNumericCfg {
            stacks_at_ip,
            has_non_tail_recursive_call,
            uses_global_self,
        } = verify_float64(prototype)?;

        let arg_fp_regs = [FPReg::D0, FPReg::D1, FPReg::D2, FPReg::D3];
        let saved_fp_regs = [FPReg::D8, FPReg::D9, FPReg::D10, FPReg::D11];
        let param_fp_regs = if has_non_tail_recursive_call {
            saved_fp_regs
        } else {
            arg_fp_regs
        };
        let expr_fp_regs = [
            FPReg::D4,
            FPReg::D5,
            FPReg::D6,
            FPReg::D7,
            FPReg::D16,
            FPReg::D17,
        ];
        let control_ptr_reg = Reg::X15;

        let mut asm = ARM64Assembler::new();
        let internal_entry_word: usize;
        let mut deopt_patches: Vec<usize> = Vec::new();

        asm.mov(control_ptr_reg, Reg::X1);

        let loop_body_word = if has_non_tail_recursive_call {
            asm.stp_pre_index(Reg::X29, Reg::X30, Reg::SpOrZr, -16);
            for (i, &reg) in arg_fp_regs.iter().enumerate().take(arity) {
                asm.ldr_d(reg, Reg::X0, (i * 8) as u16);
            }
            let call_patch = asm.bl(0);
            asm.ldp_post_index(Reg::X29, Reg::X30, Reg::SpOrZr, 16);
            asm.ret();

            internal_entry_word = asm.current_word_index();
            asm.patch_branch(call_patch, internal_entry_word);

            asm.stp_pre_index(Reg::X29, Reg::X30, Reg::SpOrZr, -96);
            asm.stp_d_offset(FPReg::D8, FPReg::D9, Reg::SpOrZr, 16);
            asm.stp_d_offset(FPReg::D10, FPReg::D11, Reg::SpOrZr, 32);
            for i in 0..arity {
                asm.fmov(saved_fp_regs[i], arg_fp_regs[i]);
            }
            Self::emit_depth_enter_arm64(&mut asm, control_ptr_reg, &mut deopt_patches);
            asm.current_word_index()
        } else {
            for (i, &reg) in arg_fp_regs.iter().enumerate().take(arity) {
                asm.ldr_d(reg, Reg::X0, (i * 8) as u16);
            }
            internal_entry_word = asm.current_word_index();
            internal_entry_word
        };

        let mut ip_to_word: HashMap<usize, usize> = HashMap::new();
        let mut pending_patches: Vec<(usize, usize)> = Vec::new();

        let fp_cond = |op: OpCode| -> Option<Condition> {
            match op {
                OpCode::Lt2 => Some(Condition::Mi),
                OpCode::Le2 => Some(Condition::Ls),
                OpCode::Gt2 => Some(Condition::Gt),
                OpCode::Ge2 => Some(Condition::Ge),
                OpCode::NumEq2 => Some(Condition::Eq),
                _ => None,
            }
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
            let depth = Self::value_slot_count(&active_stack);

            if let Some(cond) = fp_cond(op)
                && ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
            {
                asm.fcmp(expr_fp_regs[depth - 2], expr_fp_regs[depth - 1]);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.b_cond(cond.inverted(), 0), target_ip));
                active_stack.truncate(active_stack.len() - 2);
                ip += 2;
                continue;
            }

            match op {
                OpCode::GetLocal => {
                    asm.fmov(expr_fp_regs[depth], param_fp_regs[instr.operand() as usize]);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadSmallInt => {
                    asm.mov_imm64(Reg::X9, (instr.signed_operand() as f64).to_bits());
                    asm.fmov_from_x(expr_fp_regs[depth], Reg::X9);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadConst => {
                    let c = prototype.chunk.constants[instr.operand() as usize];
                    let d = c
                        .as_float()
                        .unwrap_or_else(|| c.as_fixnum().unwrap() as f64);
                    asm.mov_imm64(Reg::X9, d.to_bits());
                    asm.fmov_from_x(expr_fp_regs[depth], Reg::X9);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::GetGlobal => {
                    active_stack.push(AbstractSlot::SelfCallee);
                    ip += 1;
                }
                OpCode::Add2 => {
                    asm.fadd(
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 1],
                    );
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Sub2 => {
                    asm.fsub(
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 1],
                    );
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Mul2 => {
                    asm.fmul(
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 1],
                    );
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Div2 => {
                    // Match interpreter semantics: deoptimize on division by +0.0 or -0.0.
                    asm.fcmp_zero(expr_fp_regs[depth - 1]);
                    deopt_patches.push(asm.b_cond(Condition::Eq, 0));
                    asm.fdiv(
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 2],
                        expr_fp_regs[depth - 1],
                    );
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
                    Self::emit_cancel_check(
                        &mut asm,
                        control_ptr_reg,
                        Reg::X16,
                        &mut deopt_patches,
                    );
                    let arg_base = depth - arity;
                    for i in 0..arity {
                        asm.fmov(param_fp_regs[i], expr_fp_regs[arg_base + i]);
                    }
                    let delta =
                        (loop_body_word as isize - asm.current_word_index() as isize) as i32;
                    asm.b(delta);
                    reachable = false;
                    ip += 1;
                }
                OpCode::SelfCall | OpCode::Call => {
                    Self::emit_cancel_check(
                        &mut asm,
                        control_ptr_reg,
                        Reg::X16,
                        &mut deopt_patches,
                    );
                    let live_below = depth - arity;
                    for (i, &reg) in expr_fp_regs.iter().enumerate().take(live_below) {
                        asm.str_d(reg, Reg::SpOrZr, (48 + i * 8) as u16);
                    }
                    for i in 0..arity {
                        asm.fmov(arg_fp_regs[i], expr_fp_regs[live_below + i]);
                    }
                    let delta =
                        (internal_entry_word as isize - asm.current_word_index() as isize) as i32;
                    asm.bl(delta);
                    Self::emit_deopt_check_arm64(&mut asm, control_ptr_reg, &mut deopt_patches);
                    for (i, &reg) in expr_fp_regs.iter().enumerate().take(live_below) {
                        asm.ldr_d(reg, Reg::SpOrZr, (48 + i * 8) as u16);
                    }
                    asm.fmov(expr_fp_regs[live_below], FPReg::D0);
                    let pop_count = if op == OpCode::Call { arity + 1 } else { arity };
                    active_stack.truncate(active_stack.len() - pop_count);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::ReturnVal => {
                    asm.fmov(FPReg::D0, expr_fp_regs[0]);
                    if has_non_tail_recursive_call {
                        Self::emit_depth_leave_arm64(&mut asm, control_ptr_reg);
                        asm.ldp_d_offset(FPReg::D10, FPReg::D11, Reg::SpOrZr, 32);
                        asm.ldp_d_offset(FPReg::D8, FPReg::D9, Reg::SpOrZr, 16);
                        asm.ldp_post_index(Reg::X29, Reg::X30, Reg::SpOrZr, 96);
                    }
                    asm.ret();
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
            asm.str(Reg::X16, control_ptr_reg, 0);
            if has_non_tail_recursive_call {
                asm.ldp_d_offset(FPReg::D10, FPReg::D11, Reg::SpOrZr, 32);
                asm.ldp_d_offset(FPReg::D8, FPReg::D9, Reg::SpOrZr, 16);
                asm.ldp_post_index(Reg::X29, Reg::X30, Reg::SpOrZr, 96);
            }
            asm.ret();
        }

        self.finalize_compiled_code(
            &mut asm,
            &ip_to_word,
            &pending_patches,
            arity,
            if uses_global_self { self_sym_id } else { None },
            |ptr| {
                // SAFETY: `ptr` points to the verified AArch64 Float64Entry prologue in `MAP_JIT` memory.
                let entry: Float64Entry = unsafe { std::mem::transmute(ptr) };
                JITEntryKind::Float64(entry)
            },
        )
    }
}
