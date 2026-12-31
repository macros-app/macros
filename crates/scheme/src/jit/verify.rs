use crate::bytecode::{OpCode, Prototype};

use super::interface::{ARM64BaselineJIT, AbstractSlot};

/// Verified CFG & abstract-stack map for numeric JIT tiers (Fixnum and Float64).
pub(crate) struct VerifiedNumericCfg {
    pub stacks_at_ip: Vec<Option<Vec<AbstractSlot>>>,
    pub has_non_tail_recursive_call: bool,
    pub uses_global_self: bool,
}

/// Verified CFG & abstract-stack map for the inline-guarded `Value` JIT tier.
pub(crate) struct VerifiedGuardedCfg {
    pub stacks_at_ip: Vec<Option<Vec<AbstractSlot>>>,
    pub uses_global_self: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumericTier {
    Fixnum,
    Float64,
}

fn record_branch_target(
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

fn check_trailing_values(stk: &[AbstractSlot], count: usize) -> bool {
    stk.len() >= count
        && stk[stk.len() - count..]
            .iter()
            .all(|&s| s == AbstractSlot::Value)
}

fn check_self_call_frame(stk: &[AbstractSlot], arity: usize) -> bool {
    if stk.len() < arity + 1 {
        return false;
    }
    let cpos = stk.len() - arity - 1;
    stk[cpos] == AbstractSlot::SelfCallee
        && stk[cpos + 1..].iter().all(|&s| s == AbstractSlot::Value)
}

/// Verify that `prototype` is eligible for Tier 1 (unboxed `i64` fixnum) JIT compilation.
#[cfg_attr(
    not(any(target_arch = "aarch64", target_arch = "x86_64")),
    allow(dead_code)
)]
pub(crate) fn verify_fixnum(prototype: &Prototype) -> Option<VerifiedNumericCfg> {
    verify_numeric(prototype, NumericTier::Fixnum)
}

/// Verify that `prototype` is eligible for Tier 2 (unboxed IEEE-754 `f64`) JIT compilation.
#[cfg_attr(
    not(any(target_arch = "aarch64", target_arch = "x86_64")),
    allow(dead_code)
)]
pub(crate) fn verify_float64(prototype: &Prototype) -> Option<VerifiedNumericCfg> {
    verify_numeric(prototype, NumericTier::Float64)
}

fn verify_numeric(prototype: &Prototype, tier: NumericTier) -> Option<VerifiedNumericCfg> {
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
            let vcount = ARM64BaselineJIT::value_slot_count(&stk);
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
                    let valid = match tier {
                        NumericTier::Fixnum => c.is_fixnum(),
                        NumericTier::Float64 => c.is_float() || c.is_fixnum(),
                    };
                    if !valid {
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
                    if !check_trailing_values(&stk, 2) {
                        return None;
                    }
                    stk.pop();
                    cur += 1;
                }
                OpCode::Div2 if tier == NumericTier::Float64 => {
                    if !check_trailing_values(&stk, 2) {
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
                        || !check_trailing_values(&stk, 2)
                    {
                        return None;
                    }
                    stk.truncate(stk.len() - 2);
                    let target = (cur + 2) as isize + code[cur + 1].signed_operand() as isize;
                    if !record_branch_target(
                        target,
                        code.len(),
                        &stk,
                        &mut stacks_at_ip,
                        &mut worklist,
                    ) {
                        return None;
                    }
                    if !record_branch_target(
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
                    if !record_branch_target(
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
                    if instr.operand() as usize != arity || !check_trailing_values(&stk, arity) {
                        return None;
                    }
                    cur = code.len();
                }
                OpCode::TailCall => {
                    if instr.operand() as usize != arity || !check_self_call_frame(&stk, arity) {
                        return None;
                    }
                    cur = code.len();
                }
                OpCode::SelfCall => {
                    if instr.operand() as usize != arity || !check_trailing_values(&stk, arity) {
                        return None;
                    }
                    has_non_tail_recursive_call = true;
                    stk.truncate(stk.len() - arity);
                    stk.push(AbstractSlot::Value);
                    cur += 1;
                }
                OpCode::Call => {
                    if instr.operand() as usize != arity || !check_self_call_frame(&stk, arity) {
                        return None;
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

    Some(VerifiedNumericCfg {
        stacks_at_ip,
        has_non_tail_recursive_call,
        uses_global_self,
    })
}

/// Verify that `prototype` is eligible for Tier 3 (inline-guarded NaN-boxed `Value`) JIT compilation.
#[cfg_attr(
    not(any(target_arch = "aarch64", target_arch = "x86_64")),
    allow(dead_code)
)]
pub(crate) fn verify_guarded_value(prototype: &Prototype) -> Option<VerifiedGuardedCfg> {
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
            let vcount = ARM64BaselineJIT::value_slot_count(&stk);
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
                    if !check_trailing_values(&stk, 2) {
                        return None;
                    }
                    stk.pop();
                    cur += 1;
                }
                OpCode::Jump => {
                    let target = cur as isize + 1 + instr.signed_operand() as isize;
                    if !record_branch_target(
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
                    if !record_branch_target(
                        target,
                        code.len(),
                        &stk,
                        &mut stacks_at_ip,
                        &mut worklist,
                    ) {
                        return None;
                    }
                    if !record_branch_target(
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
                    if instr.operand() as usize != arity || !check_trailing_values(&stk, arity) {
                        return None;
                    }
                    cur = code.len();
                }
                OpCode::TailCall => {
                    if instr.operand() as usize != arity || !check_self_call_frame(&stk, arity) {
                        return None;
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

    Some(VerifiedGuardedCfg {
        stacks_at_ip,
        uses_global_self,
    })
}
