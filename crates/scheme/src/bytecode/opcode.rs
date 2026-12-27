/// Compact 8-bit bytecode opcodes for the stack VM.
///
/// Every instruction is encoded into a fixed-width 32-bit word (`Instruction`):
/// - Bits 31..24: `OpCode` (8 bits)
/// - Bits 23..0:  24-bit unsigned or signed operand
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    // Constants & literals
    LoadConst = 0,
    LoadNil,
    LoadTrue,
    LoadFalse,
    LoadVoid,
    LoadUndefined,
    LoadSmallInt,

    // Stack manipulation
    Pop,
    Dup,
    PopN,

    // Locals & boxes (assignment-converted mutable locals)
    GetLocal,
    SetLocal,
    GetLocalBoxed,
    SetLocalBoxed,
    MakeBox,
    BoxLocal,

    // Closures & captures
    MakeClosure,
    GetCapture,
    GetCaptureBoxed,
    SetCaptureBoxed,

    // Globals
    DefineGlobal,
    GetGlobal,
    SetGlobal,

    // Control flow
    Jump,
    JumpIfFalse,
    JumpIfFalsePeek,
    JumpIfTruePeek,

    // Function calls, proper tail calls & fast self-recursion
    Call,
    TailCall,
    SelfTailCall,
    SelfCall,
    ReturnVal,

    // Specialized fast-path primitives (also lowered directly by the ARM64 JIT)
    Add2,
    Sub2,
    Mul2,
    Div2,
    Lt2,
    Le2,
    Gt2,
    Ge2,
    NumEq2,
    Eq,
    NotOp,
    IsNull,
    IsPair,
    Cons,
    Car,
    Cdr,
    MakeList,
    MakeVector,

    Halt,
}

impl OpCode {
    #[inline(always)]
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::LoadConst,
            1 => Self::LoadNil,
            2 => Self::LoadTrue,
            3 => Self::LoadFalse,
            4 => Self::LoadVoid,
            5 => Self::LoadUndefined,
            6 => Self::LoadSmallInt,
            7 => Self::Pop,
            8 => Self::Dup,
            9 => Self::PopN,
            10 => Self::GetLocal,
            11 => Self::SetLocal,
            12 => Self::GetLocalBoxed,
            13 => Self::SetLocalBoxed,
            14 => Self::MakeBox,
            15 => Self::BoxLocal,
            16 => Self::MakeClosure,
            17 => Self::GetCapture,
            18 => Self::GetCaptureBoxed,
            19 => Self::SetCaptureBoxed,
            20 => Self::DefineGlobal,
            21 => Self::GetGlobal,
            22 => Self::SetGlobal,
            23 => Self::Jump,
            24 => Self::JumpIfFalse,
            25 => Self::JumpIfFalsePeek,
            26 => Self::JumpIfTruePeek,
            27 => Self::Call,
            28 => Self::TailCall,
            29 => Self::SelfTailCall,
            30 => Self::SelfCall,
            31 => Self::ReturnVal,
            32 => Self::Add2,
            33 => Self::Sub2,
            34 => Self::Mul2,
            35 => Self::Div2,
            36 => Self::Lt2,
            37 => Self::Le2,
            38 => Self::Gt2,
            39 => Self::Ge2,
            40 => Self::NumEq2,
            41 => Self::Eq,
            42 => Self::NotOp,
            43 => Self::IsNull,
            44 => Self::IsPair,
            45 => Self::Cons,
            46 => Self::Car,
            47 => Self::Cdr,
            48 => Self::MakeList,
            49 => Self::MakeVector,
            _ => Self::Halt,
        }
    }
}

/// A fixed-width 32-bit bytecode instruction.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    pub raw: u32,
}

impl Instruction {
    #[inline(always)]
    pub const fn new(op: OpCode, operand: u32) -> Self {
        debug_assert!(operand <= 0x00FF_FFFF);
        Self {
            raw: ((op as u32) << 24) | (operand & 0x00FF_FFFF),
        }
    }

    #[inline(always)]
    pub const fn with_signed(op: OpCode, signed_operand: i32) -> Self {
        debug_assert!(signed_operand >= -(1 << 23) && signed_operand < (1 << 23));
        let masked = (signed_operand as u32) & 0x00FF_FFFF;
        Self {
            raw: ((op as u32) << 24) | masked,
        }
    }

    #[inline(always)]
    pub const fn opcode(self) -> OpCode {
        OpCode::from_u8((self.raw >> 24) as u8)
    }

    #[inline(always)]
    pub const fn operand(self) -> u32 {
        self.raw & 0x00FF_FFFF
    }

    #[inline(always)]
    pub const fn signed_operand(self) -> i32 {
        ((self.raw << 8) as i32) >> 8
    }
}
