use std::collections::HashMap;

use crate::bytecode::{OpCode, Prototype};

use super::interface::{
    ARM64BaselineJIT, AbstractSlot, FixnumEntry, JITCompiledFunction, JITEntryKind,
};
use super::verify::{VerifiedNumericCfg, verify_fixnum};
use super::x86_64_assembler::{C_ARG0, C_ARG1, Gpr, X86Assembler, X86Cond};

impl ARM64BaselineJIT {
    /// Tier 1 x86-64 JIT compiler: unboxed 64-bit integer loops & recursion with hardware
    /// signed overflow checks (`add`/`sub`/`imul` + `jo`) that deoptimize cleanly to `BigInt`.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn compile_fixnum_x86(
        &mut self,
        prototype: &Prototype,
    ) -> Option<JITCompiledFunction> {
        let code = &prototype.chunk.code;
        let self_sym_id = prototype.global_self_symbol_id;
        let arity = prototype.arity;
        let VerifiedNumericCfg {
            stacks_at_ip,
            has_non_tail_recursive_call,
            uses_global_self,
        } = verify_fixnum(prototype)?;

        // Caller-saved on both System V AMD64 and Windows x64:
        let expr_regs = [Gpr::Rax, Gpr::Rcx, Gpr::Rdx, Gpr::R8, Gpr::R9, Gpr::R10];
        let internal_arg_regs = [Gpr::Rax, Gpr::Rcx, Gpr::Rdx, Gpr::R8];
        // Callee-saved on both System V AMD64 and Windows x64:
        let param_regs = [Gpr::Rbx, Gpr::R12, Gpr::R13, Gpr::R14];
        let deopt_ptr_reg = Gpr::R15;
        let scratch = Gpr::R11;

        let mut asm = X86Assembler::new();
        let internal_entry_offset: usize;
        let mut deopt_patches: Vec<usize> = Vec::new();

        let loop_body_offset = if has_non_tail_recursive_call {
            // Outer C-ABI wrapper: 1 push aligns RSP to 16 bytes before `call internal_entry`.
            asm.push(deopt_ptr_reg);
            asm.mov_rr(deopt_ptr_reg, C_ARG1);
            asm.mov_rr(scratch, C_ARG0);
            for (i, &dst) in internal_arg_regs.iter().enumerate().take(arity) {
                asm.mov_rm(dst, scratch, (i * 8) as i32);
            }
            let call_patch = asm.call_rel32();
            asm.pop(deopt_ptr_reg);
            asm.ret();

            internal_entry_offset = asm.current_offset();
            asm.patch_rel32(call_patch, internal_entry_offset);

            // Internal recursive frame: 4 pushes (32B) + 56B local frame + 8B ret = 96B (16B aligned).
            asm.push(Gpr::Rbx);
            asm.push(Gpr::R12);
            asm.push(Gpr::R13);
            asm.push(Gpr::R14);
            asm.sub_rsp_imm(56);
            for i in 0..arity {
                asm.mov_rr(param_regs[i], internal_arg_regs[i]);
            }
            Self::emit_depth_enter_x86(
                &mut asm,
                deopt_ptr_reg,
                scratch,
                Gpr::R10,
                &mut deopt_patches,
            );
            asm.current_offset()
        } else {
            // Non-recursive leaf/loop frame: 5 pushes (40B) + 8B ret = 48B (16B aligned).
            asm.push(Gpr::Rbx);
            asm.push(Gpr::R12);
            asm.push(Gpr::R13);
            asm.push(Gpr::R14);
            asm.push(deopt_ptr_reg);
            asm.mov_rr(deopt_ptr_reg, C_ARG1);
            asm.mov_rr(scratch, C_ARG0);
            for (i, &dst) in param_regs.iter().enumerate().take(arity) {
                asm.mov_rm(dst, scratch, (i * 8) as i32);
            }
            internal_entry_offset = asm.current_offset();
            internal_entry_offset
        };

        let mut ip_to_offset: HashMap<usize, usize> = HashMap::new();
        let mut pending_patches: Vec<(usize, usize)> = Vec::new();

        let emit_epilogue = |asm: &mut X86Assembler, ret_reg: Gpr, restore_depth: bool| {
            asm.mov_rr(Gpr::Rax, ret_reg);
            if has_non_tail_recursive_call {
                if restore_depth {
                    Self::emit_depth_leave_x86(asm, deopt_ptr_reg, scratch, Gpr::R10);
                }
                asm.add_rsp_imm(56);
                asm.pop(Gpr::R14);
                asm.pop(Gpr::R13);
                asm.pop(Gpr::R12);
                asm.pop(Gpr::Rbx);
            } else {
                asm.pop(deopt_ptr_reg);
                asm.pop(Gpr::R14);
                asm.pop(Gpr::R13);
                asm.pop(Gpr::R12);
                asm.pop(Gpr::Rbx);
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

            ip_to_offset.insert(ip, asm.current_offset());
            let instr = code[ip];
            let op = instr.opcode();
            let reg_depth = Self::value_slot_count(&active_stack);

            if ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
                && let Some(cond) = Self::x86_int_comparison_condition(op)
            {
                asm.cmp_rr(expr_regs[reg_depth - 2], expr_regs[reg_depth - 1]);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.jcc_rel32(cond.inverted()), target_ip));
                active_stack.truncate(active_stack.len() - 2);
                ip += 2;
                continue;
            }

            match op {
                OpCode::GetLocal => {
                    asm.mov_rr(expr_regs[reg_depth], param_regs[instr.operand() as usize]);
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
                    asm.add_rr(expr_regs[reg_depth - 2], expr_regs[reg_depth - 1]);
                    deopt_patches.push(asm.jcc_rel32(X86Cond::Overflow));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Sub2 => {
                    asm.sub_rr(expr_regs[reg_depth - 2], expr_regs[reg_depth - 1]);
                    deopt_patches.push(asm.jcc_rel32(X86Cond::Overflow));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Mul2 => {
                    asm.imul_rr(expr_regs[reg_depth - 2], expr_regs[reg_depth - 1]);
                    deopt_patches.push(asm.jcc_rel32(X86Cond::Overflow));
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
                        deopt_ptr_reg,
                        scratch,
                        &mut deopt_patches,
                    );
                    let arg_base = reg_depth - arity;
                    for i in 0..arity {
                        asm.mov_rr(param_regs[i], expr_regs[arg_base + i]);
                    }
                    let patch = asm.jmp_rel32();
                    asm.patch_rel32(patch, loop_body_offset);
                    reachable = false;
                    ip += 1;
                }
                OpCode::SelfCall | OpCode::Call => {
                    Self::emit_cancel_check_x86(
                        &mut asm,
                        deopt_ptr_reg,
                        scratch,
                        &mut deopt_patches,
                    );
                    let live_below = reg_depth - arity;
                    for (i, &reg) in expr_regs.iter().enumerate().take(live_below) {
                        asm.mov_mr(Gpr::Rsp, (i * 8) as i32, reg);
                    }
                    // Ascending order is clobber-free because `live_below + i >= i`.
                    for i in 0..arity {
                        asm.mov_rr(internal_arg_regs[i], expr_regs[live_below + i]);
                    }
                    let call_patch = asm.call_rel32();
                    asm.patch_rel32(call_patch, internal_entry_offset);
                    Self::emit_deopt_check_x86(
                        &mut asm,
                        deopt_ptr_reg,
                        scratch,
                        &mut deopt_patches,
                    );
                    // Preserve return value (`Rax`) in `scratch` before restoring `expr_regs[0]` (`Rax`).
                    asm.mov_rr(scratch, Gpr::Rax);
                    for (i, &reg) in expr_regs.iter().enumerate().take(live_below) {
                        asm.mov_rm(reg, Gpr::Rsp, (i * 8) as i32);
                    }
                    asm.mov_rr(expr_regs[live_below], scratch);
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
            let deopt_offset = asm.current_offset();
            for p in deopt_patches {
                asm.patch_rel32(p, deopt_offset);
            }
            asm.mov_imm64(scratch, 1);
            asm.mov_mr(deopt_ptr_reg, 0, scratch);
            emit_epilogue(&mut asm, scratch, false);
        }

        self.finalize_compiled_code_x86(
            &mut asm,
            &ip_to_offset,
            &pending_patches,
            arity,
            if uses_global_self { self_sym_id } else { None },
            |ptr| {
                // SAFETY: `ptr` points to the verified x86-64 FixnumEntry prologue in RX JIT memory.
                let entry: FixnumEntry = unsafe { std::mem::transmute(ptr) };
                JITEntryKind::Fixnum(entry)
            },
        )
    }
}
