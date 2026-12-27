use std::collections::HashMap;

use crate::bytecode::{OpCode, Prototype};
use crate::value::{HeapObjectKind, Value};

use super::arm64_assembler::{ARM64Assembler, Condition, Reg};
use super::interface::{
    ARM64BaselineJIT, AbstractSlot, GuardedValueEntry, JITCompiledFunction, JITEntryKind,
};

impl ARM64BaselineJIT {
    /// Tier 3 ARM64 JIT compiler: inline-guarded NaN-boxed `Value` loops with zero-call
    /// `car`/`cdr`/`null?`/`pair?`/`not`/`eq?` loads from `Heap.pair_cells`, checked 48-bit
    /// fixnum math, and sound deoptimization back to the bytecode VM.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn compile_guarded_value(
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

        let param_regs = [Reg::X0, Reg::X1, Reg::X2, Reg::X3];
        let expr_regs = [Reg::X9, Reg::X10, Reg::X11, Reg::X12, Reg::X13, Reg::X14];
        let pair_base_reg = Reg::X4;
        let deopt_ptr_reg = Reg::X5;
        let tmp0 = Reg::X6;
        let tmp1 = Reg::X7;
        let tmp2 = Reg::X8;
        let false_reg = Reg::X15;
        let true_reg = Reg::X16;
        let fix_tag_reg = Reg::X17;

        let pair_tag_high: u64 = (Value::TAG_HEAP >> 32) | (HeapObjectKind::Pair as u64);
        let fix_tag_high: u16 = 0xFFFA;

        let mut asm = ARM64Assembler::new();
        asm.mov(pair_base_reg, Reg::X1);
        asm.mov(deopt_ptr_reg, Reg::X2);
        for i in (0..arity).rev() {
            asm.ldr(param_regs[i], Reg::X0, (i * 8) as u16);
        }
        asm.mov_imm64(false_reg, Value::FALSE.raw_bits);
        asm.mov_imm64(true_reg, Value::TRUE.raw_bits);
        asm.mov_imm64(fix_tag_reg, Value::TAG_FIXNUM);

        let loop_body_word = asm.current_word_index();
        let mut ip_to_word: HashMap<usize, usize> = HashMap::new();
        let mut pending_patches: Vec<(usize, usize)> = Vec::new();
        let mut deopt_patches: Vec<usize> = Vec::new();

        let emit_pair_guard = |asm: &mut ARM64Assembler, reg: Reg, deopts: &mut Vec<usize>| {
            asm.lsr_imm(tmp0, reg, 32);
            asm.mov_imm64(tmp1, pair_tag_high);
            asm.cmp(tmp0, tmp1);
            deopts.push(asm.b_cond(Condition::Ne, 0));
        };

        let emit_fixnum_unbox =
            |asm: &mut ARM64Assembler, src: Reg, dst: Reg, deopts: &mut Vec<usize>| {
                asm.lsr_imm(tmp2, src, 48);
                asm.movz(dst, fix_tag_high, 0);
                asm.cmp(tmp2, dst);
                deopts.push(asm.b_cond(Condition::Ne, 0));
                asm.sbfx_low(dst, src, 48);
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

            if op == OpCode::IsNull
                && ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
            {
                asm.mov_imm64(tmp0, Value::NIL.raw_bits);
                asm.cmp(expr_regs[depth - 1], tmp0);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.b_cond(Condition::Ne, 0), target_ip));
                active_stack.pop();
                ip += 2;
                continue;
            }

            if op == OpCode::IsPair
                && ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
            {
                asm.lsr_imm(tmp0, expr_regs[depth - 1], 32);
                asm.mov_imm64(tmp1, pair_tag_high);
                asm.cmp(tmp0, tmp1);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.b_cond(Condition::Ne, 0), target_ip));
                active_stack.pop();
                ip += 2;
                continue;
            }

            if ip + 1 < code.len()
                && code[ip + 1].opcode() == OpCode::JumpIfFalse
                && stacks_at_ip[ip + 1].is_none()
                && let Some(cond) = Self::int_comparison_condition(op)
            {
                emit_fixnum_unbox(&mut asm, expr_regs[depth - 2], tmp0, &mut deopt_patches);
                emit_fixnum_unbox(&mut asm, expr_regs[depth - 1], tmp1, &mut deopt_patches);
                asm.cmp(tmp0, tmp1);
                let target_ip =
                    ((ip + 2) as isize + code[ip + 1].signed_operand() as isize) as usize;
                pending_patches.push((asm.b_cond(cond.inverted(), 0), target_ip));
                active_stack.truncate(active_stack.len() - 2);
                ip += 2;
                continue;
            }

            match op {
                OpCode::GetLocal => {
                    asm.mov(expr_regs[depth], param_regs[instr.operand() as usize]);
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
                    asm.mov(expr_regs[depth], true_reg);
                    active_stack.push(AbstractSlot::Value);
                    ip += 1;
                }
                OpCode::LoadFalse => {
                    asm.mov(expr_regs[depth], false_reg);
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
                    asm.ubfx_low(tmp0, reg, 32);
                    asm.add_shifted_lsl(tmp0, pair_base_reg, tmp0, 4);
                    asm.ldr(reg, tmp0, if op == OpCode::Car { 0 } else { 8 });
                    ip += 1;
                }
                OpCode::IsNull => {
                    let reg = expr_regs[depth - 1];
                    asm.mov_imm64(tmp0, Value::NIL.raw_bits);
                    asm.cmp(reg, tmp0);
                    asm.csel(reg, true_reg, false_reg, Condition::Eq);
                    ip += 1;
                }
                OpCode::IsPair => {
                    let reg = expr_regs[depth - 1];
                    asm.lsr_imm(tmp0, reg, 32);
                    asm.mov_imm64(tmp1, pair_tag_high);
                    asm.cmp(tmp0, tmp1);
                    asm.csel(reg, true_reg, false_reg, Condition::Eq);
                    ip += 1;
                }
                OpCode::NotOp => {
                    let reg = expr_regs[depth - 1];
                    asm.cmp(reg, false_reg);
                    asm.csel(reg, true_reg, false_reg, Condition::Eq);
                    ip += 1;
                }
                OpCode::Eq => {
                    asm.cmp(expr_regs[depth - 2], expr_regs[depth - 1]);
                    asm.csel(expr_regs[depth - 2], true_reg, false_reg, Condition::Eq);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Add2 | OpCode::Sub2 => {
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 2], tmp0, &mut deopt_patches);
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 1], tmp1, &mut deopt_patches);
                    if op == OpCode::Add2 {
                        asm.add(tmp0, tmp0, tmp1);
                    } else {
                        asm.sub(tmp0, tmp0, tmp1);
                    }
                    asm.sbfx_low(tmp1, tmp0, 48);
                    asm.cmp(tmp0, tmp1);
                    deopt_patches.push(asm.b_cond(Condition::Ne, 0));
                    asm.ubfx_low(tmp0, tmp0, 48);
                    asm.orr(expr_regs[depth - 2], fix_tag_reg, tmp0);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Lt2 | OpCode::Le2 | OpCode::Gt2 | OpCode::Ge2 | OpCode::NumEq2 => {
                    let cond = Self::int_comparison_condition(op).unwrap();
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 2], tmp0, &mut deopt_patches);
                    emit_fixnum_unbox(&mut asm, expr_regs[depth - 1], tmp1, &mut deopt_patches);
                    asm.cmp(tmp0, tmp1);
                    asm.csel(expr_regs[depth - 2], true_reg, false_reg, cond);
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::Jump => {
                    let target_ip = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    pending_patches.push((asm.b(0), target_ip));
                    reachable = false;
                    ip += 1;
                }
                OpCode::JumpIfFalse => {
                    asm.cmp(expr_regs[depth - 1], false_reg);
                    let target_ip = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    pending_patches.push((asm.b_cond(Condition::Eq, 0), target_ip));
                    active_stack.pop();
                    ip += 1;
                }
                OpCode::SelfTailCall | OpCode::TailCall => {
                    Self::emit_cancel_check(&mut asm, deopt_ptr_reg, tmp0, &mut deopt_patches);
                    let arg_base = depth - arity;
                    for i in 0..arity {
                        asm.mov(param_regs[i], expr_regs[arg_base + i]);
                    }
                    let delta =
                        (loop_body_word as isize - asm.current_word_index() as isize) as i32;
                    asm.b(delta);
                    reachable = false;
                    ip += 1;
                }
                OpCode::ReturnVal => {
                    asm.mov(Reg::X0, expr_regs[0]);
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
            asm.movz(tmp0, 1, 0);
            asm.str(tmp0, deopt_ptr_reg, 0);
            asm.mov(Reg::X0, false_reg);
            asm.ret();
        }

        self.finalize_compiled_code(
            &mut asm,
            &ip_to_word,
            &pending_patches,
            arity,
            if uses_global_self { self_sym_id } else { None },
            |ptr| {
                // SAFETY: `ptr` points to the verified AArch64 GuardedValueEntry prologue in `MAP_JIT` memory.
                let entry: GuardedValueEntry = unsafe { std::mem::transmute(ptr) };
                JITEntryKind::GuardedValue(entry)
            },
        )
    }
}
