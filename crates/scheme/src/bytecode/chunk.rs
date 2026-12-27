use std::sync::{Arc, Weak};

use crate::frontend::SourceSpan;
use crate::jit::JITCompiledFunction;
use crate::value::{SymbolInterner, Value};

use super::opcode::{Instruction, OpCode};

/// Describes how a closure captures a single free variable from its enclosing frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureDescriptor {
    pub is_local: bool,
    pub index: u16,
    pub is_boxed: bool,
}

#[derive(Debug, Clone)]
struct SpanRun {
    start_ip: usize,
    span: SourceSpan,
}

/// Holds a compiled sequence of bytecode instructions, constant pool, nested prototypes,
/// and run-length encoded source spans for diagnostics & stack traces.
#[derive(Default)]
pub struct Chunk {
    pub code: Vec<Instruction>,
    pub constants: Vec<Value>,
    pub prototypes: Vec<Arc<Prototype>>,
    span_runs: Vec<SpanRun>,
}

impl Chunk {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn emit_instr(&mut self, instruction: Instruction, span: &SourceSpan) {
        let ip = self.code.len();
        self.code.push(instruction);
        if self.span_runs.last().is_none_or(|r| &r.span != span) {
            self.span_runs.push(SpanRun {
                start_ip: ip,
                span: span.clone(),
            });
        }
    }

    #[inline]
    pub fn emit(&mut self, op: OpCode, operand: u32, span: &SourceSpan) {
        self.emit_instr(Instruction::new(op, operand), span);
    }

    #[inline]
    pub fn emit_signed(&mut self, op: OpCode, signed_operand: i32, span: &SourceSpan) {
        self.emit_instr(Instruction::with_signed(op, signed_operand), span);
    }

    pub fn emit_jump(&mut self, op: OpCode, span: &SourceSpan) -> usize {
        let idx = self.code.len();
        self.emit_signed(op, 0, span);
        idx
    }

    pub fn patch_jump(&mut self, index: usize) {
        let target = self.code.len();
        let delta = (target as isize - (index as isize + 1)) as i32;
        let op = self.code[index].opcode();
        self.code[index] = Instruction::with_signed(op, delta);
    }

    pub fn add_constant(&mut self, value: Value) -> u32 {
        if !value.is_heap_object()
            && let Some(existing) = self.constants.iter().position(|&v| v == value)
        {
            return existing as u32;
        }
        let idx = self.constants.len() as u32;
        self.constants.push(value);
        idx
    }

    pub fn add_prototype(&mut self, proto: Arc<Prototype>) -> u32 {
        let idx = self.prototypes.len() as u32;
        self.prototypes.push(proto);
        idx
    }

    /// Binary searches the RLE span table.
    pub fn span_at(&self, ip: usize) -> Option<&SourceSpan> {
        if self.span_runs.is_empty() || ip >= self.code.len() {
            return None;
        }
        let idx = self.span_runs.partition_point(|r| r.start_ip <= ip);
        if idx == 0 {
            Some(&self.span_runs[0].span)
        } else {
            Some(&self.span_runs[idx - 1].span)
        }
    }
}

/// Mutable JIT tiering state stored per-prototype in `VM::jit_states` (plain mutable table, no locks).
#[derive(Default)]
pub struct PrototypeJitState {
    pub invocation_count: u64,
    pub jit_attempted: bool,
    pub compiled_entry: Option<JITCompiledFunction>,
    pub prototype_weak: Option<Weak<Prototype>>,
}

/// Immutable compiled function metadata (bytecode chunk, arity, capture layout, and dense VM prototype ID).
pub struct Prototype {
    pub id: u32,
    pub name: String,
    pub arity: usize,
    pub is_variadic: bool,
    pub chunk: Chunk,
    pub captures: Vec<CaptureDescriptor>,
    pub global_self_symbol_id: Option<u32>,
    pub docstring: Option<String>,
    pub definition_span: Option<SourceSpan>,
}

impl Prototype {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u32,
        name: String,
        arity: usize,
        is_variadic: bool,
        chunk: Chunk,
        captures: Vec<CaptureDescriptor>,
        global_self_symbol_id: Option<u32>,
        docstring: Option<String>,
        definition_span: Option<SourceSpan>,
    ) -> Self {
        Self {
            id,
            name,
            arity,
            is_variadic,
            chunk,
            captures,
            global_self_symbol_id,
            docstring,
            definition_span,
        }
    }

    /// Collects all heap constant values recursively across this prototype and nested prototypes.
    pub fn collect_constants(&self, out: &mut Vec<Value>) {
        for &v in &self.chunk.constants {
            if v.is_heap_object() {
                out.push(v);
            }
        }
        for nested in &self.chunk.prototypes {
            nested.collect_constants(out);
        }
    }

    pub fn disassemble<F>(&self, interner: &SymbolInterner, format_value: &F) -> String
    where
        F: Fn(Value) -> String,
    {
        let mut lines = Vec::new();
        let var_suffix = if self.is_variadic { "+" } else { "" };
        lines.push(format!(
            "=== Prototype '{}' (arity: {}{}, captures: {}) ===",
            self.name,
            self.arity,
            var_suffix,
            self.captures.len()
        ));

        for (ip, instr) in self.chunk.code.iter().enumerate() {
            let op = instr.opcode();
            let detail = match op {
                OpCode::LoadConst => {
                    let idx = instr.operand() as usize;
                    let val_str = self
                        .chunk
                        .constants
                        .get(idx)
                        .map(|&v| format_value(v))
                        .unwrap_or_else(|| "?".to_string());
                    format!(" #{idx} ({val_str})")
                }
                OpCode::LoadSmallInt => format!(" {}", instr.signed_operand()),
                OpCode::GetLocal
                | OpCode::SetLocal
                | OpCode::GetLocalBoxed
                | OpCode::SetLocalBoxed
                | OpCode::BoxLocal
                | OpCode::GetCapture
                | OpCode::GetCaptureBoxed
                | OpCode::SetCaptureBoxed
                | OpCode::Call
                | OpCode::TailCall
                | OpCode::SelfTailCall
                | OpCode::SelfCall
                | OpCode::MakeList
                | OpCode::MakeVector
                | OpCode::PopN => format!(" {}", instr.operand()),
                OpCode::DefineGlobal | OpCode::GetGlobal | OpCode::SetGlobal => {
                    format!(" '{}'", interner.name(instr.operand()))
                }
                OpCode::MakeClosure => {
                    let idx = instr.operand() as usize;
                    let pname = self
                        .chunk
                        .prototypes
                        .get(idx)
                        .map(|p| p.name.as_str())
                        .unwrap_or("?");
                    format!(" proto#{idx} ({pname})")
                }
                OpCode::Jump
                | OpCode::JumpIfFalse
                | OpCode::JumpIfFalsePeek
                | OpCode::JumpIfTruePeek => {
                    let target = (ip as isize + 1 + instr.signed_operand() as isize) as usize;
                    format!(" -> {target:04} (delta {})", instr.signed_operand())
                }
                _ => String::new(),
            };
            lines.push(format!("  {ip:04}  {:<16}{detail}", format!("{op:?}")));
        }

        for nested in &self.chunk.prototypes {
            lines.push(String::new());
            lines.push(nested.disassemble(interner, format_value));
        }
        lines.join("\n")
    }
}
