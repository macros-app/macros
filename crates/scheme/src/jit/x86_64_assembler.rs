#![allow(dead_code)]

use std::ffi::c_void;

/// Pure-Rust x86-64 (AMD64) instruction encoder with zero C/LLVM dependencies.
pub struct X86Assembler {
    pub bytes: Vec<u8>,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gpr {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Gpr {
    #[inline]
    pub const fn low3(self) -> u8 {
        (self as u8) & 0x07
    }

    #[inline]
    pub const fn is_ext(self) -> bool {
        (self as u8) >= 8
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Xmm {
    Xmm0 = 0,
    Xmm1 = 1,
    Xmm2 = 2,
    Xmm3 = 3,
    Xmm4 = 4,
    Xmm5 = 5,
    Xmm6 = 6,
    Xmm7 = 7,
    Xmm8 = 8,
    Xmm9 = 9,
    Xmm10 = 10,
    Xmm11 = 11,
    Xmm12 = 12,
    Xmm13 = 13,
    Xmm14 = 14,
    Xmm15 = 15,
}

impl Xmm {
    #[inline]
    pub const fn low3(self) -> u8 {
        (self as u8) & 0x07
    }

    #[inline]
    pub const fn is_ext(self) -> bool {
        (self as u8) >= 8
    }
}

/// x86-64 condition code low nibble (used in `0F 8x` jcc, `0F 9x` setcc, `0F 4x` cmovcc).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X86Cond {
    Overflow = 0x0,
    Below = 0x2,   // CF=1 (unsigned <)
    AboveEq = 0x3, // CF=0 (unsigned >=)
    Eq = 0x4,      // ZF=1
    Ne = 0x5,      // ZF=0
    BelowEq = 0x6, // CF=1 || ZF=1 (unsigned <=)
    Above = 0x7,   // CF=0 && ZF=0 (unsigned >)
    Parity = 0xA,  // PF=1 (NaN / unordered)
    Lt = 0xC,      // SF != OF (signed <)
    Ge = 0xD,      // SF == OF (signed >=)
    Le = 0xE,      // ZF=1 || SF != OF (signed <=)
    Gt = 0xF,      // ZF=0 && SF == OF (signed >)
}

impl X86Cond {
    #[inline]
    pub const fn inverted(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Ge => Self::Lt,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Below => Self::AboveEq,
            Self::AboveEq => Self::Below,
            Self::BelowEq => Self::Above,
            Self::Above => Self::BelowEq,
            Self::Overflow => Self::Overflow,
            Self::Parity => Self::Parity,
        }
    }
}

/// C-ABI first three integer argument registers (System V AMD64 vs. Windows x64).
#[cfg(not(windows))]
pub const C_ARG0: Gpr = Gpr::Rdi;
#[cfg(not(windows))]
pub const C_ARG1: Gpr = Gpr::Rsi;
#[cfg(not(windows))]
pub const C_ARG2: Gpr = Gpr::Rdx;

#[cfg(windows)]
pub const C_ARG0: Gpr = Gpr::Rcx;
#[cfg(windows)]
pub const C_ARG1: Gpr = Gpr::Rdx;
#[cfg(windows)]
pub const C_ARG2: Gpr = Gpr::R8;

impl Default for X86Assembler {
    fn default() -> Self {
        Self::new()
    }
}

impl X86Assembler {
    pub fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(256),
        }
    }

    #[inline]
    pub fn current_offset(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    fn emit_u8(&mut self, b: u8) {
        self.bytes.push(b);
    }

    #[inline]
    fn emit_i32(&mut self, v: i32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn emit_u32(&mut self, v: u32) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn emit_u64(&mut self, v: u64) {
        self.bytes.extend_from_slice(&v.to_le_bytes());
    }

    /// Emits a REX prefix byte if required (`w`, `r_ext`, `x_ext`, `b_ext`, or `force`).
    #[inline]
    fn emit_rex(&mut self, w: bool, r_ext: bool, x_ext: bool, b_ext: bool, force: bool) {
        if w || r_ext || x_ext || b_ext || force {
            let rex = 0x40
                | ((w as u8) << 3)
                | ((r_ext as u8) << 2)
                | ((x_ext as u8) << 1)
                | (b_ext as u8);
            self.emit_u8(rex);
        }
    }

    /// Emits ModR/M (+ SIB if `base` is `RSP`/`R12`) + optional `disp8`/`disp32` for `[base + disp]`.
    fn emit_modrm_mem(&mut self, reg_field: u8, base: Gpr, disp: i32) {
        let base_low = base.low3();
        let reg_bits = (reg_field & 0x07) << 3;
        let needs_sib = base_low == 4; // RSP / R12

        if disp == 0 && base_low != 5 {
            // mod = 00
            self.emit_u8(reg_bits | base_low);
            if needs_sib {
                self.emit_u8(0x24); // scale=1, index=none(RSP), base=RSP/R12
            }
        } else if let Ok(d8) = i8::try_from(disp) {
            // mod = 01
            self.emit_u8(0x40 | reg_bits | base_low);
            if needs_sib {
                self.emit_u8(0x24);
            }
            self.emit_u8(d8 as u8);
        } else {
            // mod = 10
            self.emit_u8(0x80 | reg_bits | base_low);
            if needs_sib {
                self.emit_u8(0x24);
            }
            self.emit_i32(disp);
        }
    }

    #[inline]
    fn emit_modrm_reg(&mut self, reg_field: u8, rm_reg: u8) {
        self.emit_u8(0xC0 | ((reg_field & 0x07) << 3) | (rm_reg & 0x07));
    }

    // --- Stack & Control Flow ---

    pub fn push(&mut self, r: Gpr) {
        self.emit_rex(false, false, false, r.is_ext(), false);
        self.emit_u8(0x50 + r.low3());
    }

    pub fn pop(&mut self, r: Gpr) {
        self.emit_rex(false, false, false, r.is_ext(), false);
        self.emit_u8(0x58 + r.low3());
    }

    pub fn ret(&mut self) {
        self.emit_u8(0xC3);
    }

    pub fn sub_rsp_imm(&mut self, imm: i32) {
        self.emit_rex(true, false, false, false, false);
        if let Ok(d8) = i8::try_from(imm) {
            self.emit_u8(0x83);
            self.emit_modrm_reg(5, Gpr::Rsp.low3());
            self.emit_u8(d8 as u8);
        } else {
            self.emit_u8(0x81);
            self.emit_modrm_reg(5, Gpr::Rsp.low3());
            self.emit_i32(imm);
        }
    }

    pub fn add_rsp_imm(&mut self, imm: i32) {
        self.emit_rex(true, false, false, false, false);
        if let Ok(d8) = i8::try_from(imm) {
            self.emit_u8(0x83);
            self.emit_modrm_reg(0, Gpr::Rsp.low3());
            self.emit_u8(d8 as u8);
        } else {
            self.emit_u8(0x81);
            self.emit_modrm_reg(0, Gpr::Rsp.low3());
            self.emit_i32(imm);
        }
    }

    /// Emits `jmp rel32` and returns the byte offset of the 4-byte `rel32` field for patching.
    pub fn jmp_rel32(&mut self) -> usize {
        self.emit_u8(0xE9);
        let patch_offset = self.bytes.len();
        self.emit_i32(0);
        patch_offset
    }

    /// Emits `jcc rel32` (`0F 8x rel32`) and returns the byte offset of the 4-byte `rel32` field.
    pub fn jcc_rel32(&mut self, cond: X86Cond) -> usize {
        self.emit_u8(0x0F);
        self.emit_u8(0x80 | (cond as u8));
        let patch_offset = self.bytes.len();
        self.emit_i32(0);
        patch_offset
    }

    /// Emits `call rel32` (`E8 rel32`) and returns the byte offset of the 4-byte `rel32` field.
    pub fn call_rel32(&mut self) -> usize {
        self.emit_u8(0xE8);
        let patch_offset = self.bytes.len();
        self.emit_i32(0);
        patch_offset
    }

    /// Patches a `jmp_rel32` / `jcc_rel32` / `call_rel32` field to jump to `target_offset`.
    pub fn patch_rel32(&mut self, patch_offset: usize, target_offset: usize) {
        let rel = (target_offset as isize - (patch_offset as isize + 4)) as i32;
        self.bytes[patch_offset..patch_offset + 4].copy_from_slice(&rel.to_le_bytes());
    }

    // --- 64-Bit General-Purpose Moves & Memory ---

    /// `mov dst, src` (64-bit).
    pub fn mov_rr(&mut self, dst: Gpr, src: Gpr) {
        if dst == src {
            return;
        }
        self.emit_rex(true, src.is_ext(), false, dst.is_ext(), false);
        self.emit_u8(0x89);
        self.emit_modrm_reg(src.low3(), dst.low3());
    }

    /// `mov dst32, src32` (zero-extends low 32 bits of `src` into 64-bit `dst`).
    pub fn mov_zext32(&mut self, dst: Gpr, src: Gpr) {
        self.emit_rex(false, src.is_ext(), false, dst.is_ext(), false);
        self.emit_u8(0x89);
        self.emit_modrm_reg(src.low3(), dst.low3());
    }

    /// Loads an arbitrary 64-bit immediate into `dst` (does NOT affect flags).
    pub fn mov_imm64(&mut self, dst: Gpr, imm: u64) {
        if imm <= u32::MAX as u64 {
            // `mov r32, imm32` zero-extends to 64 bits and leaves flags untouched.
            self.emit_rex(false, false, false, dst.is_ext(), false);
            self.emit_u8(0xB8 + dst.low3());
            self.emit_u32(imm as u32);
        } else if (imm as i64) >= i32::MIN as i64 && (imm as i64) <= i32::MAX as i64 {
            // `mov r/m64, imm32` (sign-extended).
            self.emit_rex(true, false, false, dst.is_ext(), false);
            self.emit_u8(0xC7);
            self.emit_modrm_reg(0, dst.low3());
            self.emit_i32(imm as i32);
        } else {
            // `movabs r64, imm64`
            self.emit_rex(true, false, false, dst.is_ext(), false);
            self.emit_u8(0xB8 + dst.low3());
            self.emit_u64(imm);
        }
    }

    /// `mov dst, [base + disp]` (64-bit load).
    pub fn mov_rm(&mut self, dst: Gpr, base: Gpr, disp: i32) {
        self.emit_rex(true, dst.is_ext(), false, base.is_ext(), false);
        self.emit_u8(0x8B);
        self.emit_modrm_mem(dst.low3(), base, disp);
    }

    /// `mov [base + disp], src` (64-bit store).
    pub fn mov_mr(&mut self, base: Gpr, disp: i32, src: Gpr) {
        self.emit_rex(true, src.is_ext(), false, base.is_ext(), false);
        self.emit_u8(0x89);
        self.emit_modrm_mem(src.low3(), base, disp);
    }

    // --- 64-Bit Integer ALU, Bitwise & Comparisons ---

    /// `add dst, src` (sets OF on signed overflow).
    pub fn add_rr(&mut self, dst: Gpr, src: Gpr) {
        self.emit_rex(true, src.is_ext(), false, dst.is_ext(), false);
        self.emit_u8(0x01);
        self.emit_modrm_reg(src.low3(), dst.low3());
    }

    /// `sub dst, src` (sets OF on signed overflow).
    pub fn sub_rr(&mut self, dst: Gpr, src: Gpr) {
        self.emit_rex(true, src.is_ext(), false, dst.is_ext(), false);
        self.emit_u8(0x29);
        self.emit_modrm_reg(src.low3(), dst.low3());
    }

    /// `imul dst, src` (64-bit signed multiply; sets OF and CF if result overflows signed 64-bit).
    pub fn imul_rr(&mut self, dst: Gpr, src: Gpr) {
        self.emit_rex(true, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0xAF);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `or dst, src`.
    pub fn or_rr(&mut self, dst: Gpr, src: Gpr) {
        self.emit_rex(true, src.is_ext(), false, dst.is_ext(), false);
        self.emit_u8(0x09);
        self.emit_modrm_reg(src.low3(), dst.low3());
    }

    /// `shl dst, imm8`.
    pub fn shl_imm(&mut self, dst: Gpr, shift: u8) {
        self.emit_rex(true, false, false, dst.is_ext(), false);
        self.emit_u8(0xC1);
        self.emit_modrm_reg(4, dst.low3());
        self.emit_u8(shift & 0x3F);
    }

    /// `shr dst, imm8` (logical shift right).
    pub fn shr_imm(&mut self, dst: Gpr, shift: u8) {
        self.emit_rex(true, false, false, dst.is_ext(), false);
        self.emit_u8(0xC1);
        self.emit_modrm_reg(5, dst.low3());
        self.emit_u8(shift & 0x3F);
    }

    /// `sar dst, imm8` (arithmetic shift right).
    pub fn sar_imm(&mut self, dst: Gpr, shift: u8) {
        self.emit_rex(true, false, false, dst.is_ext(), false);
        self.emit_u8(0xC1);
        self.emit_modrm_reg(7, dst.low3());
        self.emit_u8(shift & 0x3F);
    }

    /// `cmp lhs, rhs` (computes flags for `lhs - rhs`).
    pub fn cmp_rr(&mut self, lhs: Gpr, rhs: Gpr) {
        self.emit_rex(true, rhs.is_ext(), false, lhs.is_ext(), false);
        self.emit_u8(0x39);
        self.emit_modrm_reg(rhs.low3(), lhs.low3());
    }

    /// `cmp lhs, imm32` (sign-extended 32-bit immediate).
    pub fn cmp_ri32(&mut self, lhs: Gpr, imm: i32) {
        self.emit_rex(true, false, false, lhs.is_ext(), false);
        if let Ok(d8) = i8::try_from(imm) {
            self.emit_u8(0x83);
            self.emit_modrm_reg(7, lhs.low3());
            self.emit_u8(d8 as u8);
        } else {
            self.emit_u8(0x81);
            self.emit_modrm_reg(7, lhs.low3());
            self.emit_i32(imm);
        }
    }

    /// `test a, b`.
    pub fn test_rr(&mut self, a: Gpr, b: Gpr) {
        self.emit_rex(true, b.is_ext(), false, a.is_ext(), false);
        self.emit_u8(0x85);
        self.emit_modrm_reg(b.low3(), a.low3());
    }

    /// Sets `dst = 1` if `cond` holds, else `0` (64-bit zero-extended).
    pub fn setcc_zext(&mut self, dst: Gpr, cond: X86Cond) {
        // Force a REX prefix for RSP/RBP/RSI/RDI (indices 4..7) so low-byte reg is spl/bpl/sil/dil.
        let force_rex = (dst as u8) >= 4;
        self.emit_rex(false, false, false, dst.is_ext(), force_rex);
        self.emit_u8(0x0F);
        self.emit_u8(0x90 | (cond as u8));
        self.emit_modrm_reg(0, dst.low3());
        // `movzx dst, dst_low8`
        self.emit_rex(true, dst.is_ext(), false, dst.is_ext(), force_rex);
        self.emit_u8(0x0F);
        self.emit_u8(0xB6);
        self.emit_modrm_reg(dst.low3(), dst.low3());
    }

    /// `cmovcc dst, src` (moves `src` into `dst` if `cond` holds).
    pub fn cmovcc(&mut self, dst: Gpr, src: Gpr, cond: X86Cond) {
        self.emit_rex(true, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x40 | (cond as u8));
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    // --- SSE2 Scalar Double-Precision (`f64`) Operations ---

    /// `movsd dst, src`.
    pub fn movsd_rr(&mut self, dst: Xmm, src: Xmm) {
        if dst == src {
            return;
        }
        self.emit_u8(0xF2);
        self.emit_rex(false, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x10);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `movsd dst, [base + disp]` (load `f64`).
    pub fn movsd_rm(&mut self, dst: Xmm, base: Gpr, disp: i32) {
        self.emit_u8(0xF2);
        self.emit_rex(false, dst.is_ext(), false, base.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x10);
        self.emit_modrm_mem(dst.low3(), base, disp);
    }

    /// `movsd [base + disp], src` (store `f64`).
    pub fn movsd_mr(&mut self, base: Gpr, disp: i32, src: Xmm) {
        self.emit_u8(0xF2);
        self.emit_rex(false, src.is_ext(), false, base.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x11);
        self.emit_modrm_mem(src.low3(), base, disp);
    }

    /// `movq dst_xmm, src_gpr` (bitwise 64-bit move from GPR to XMM).
    pub fn movq_xmm_gpr(&mut self, dst: Xmm, src: Gpr) {
        self.emit_u8(0x66);
        self.emit_rex(true, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x6E);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `movq dst_gpr, src_xmm` (bitwise 64-bit move from XMM to GPR).
    pub fn movq_gpr_xmm(&mut self, dst: Gpr, src: Xmm) {
        self.emit_u8(0x66);
        self.emit_rex(true, src.is_ext(), false, dst.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x7E);
        self.emit_modrm_reg(src.low3(), dst.low3());
    }

    /// `addsd dst, src`.
    pub fn addsd(&mut self, dst: Xmm, src: Xmm) {
        self.emit_u8(0xF2);
        self.emit_rex(false, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x58);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `subsd dst, src`.
    pub fn subsd(&mut self, dst: Xmm, src: Xmm) {
        self.emit_u8(0xF2);
        self.emit_rex(false, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x5C);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `mulsd dst, src`.
    pub fn mulsd(&mut self, dst: Xmm, src: Xmm) {
        self.emit_u8(0xF2);
        self.emit_rex(false, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x59);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `divsd dst, src`.
    pub fn divsd(&mut self, dst: Xmm, src: Xmm) {
        self.emit_u8(0xF2);
        self.emit_rex(false, dst.is_ext(), false, src.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x5E);
        self.emit_modrm_reg(dst.low3(), src.low3());
    }

    /// `ucomisd lhs, rhs` (sets ZF, PF, CF for IEEE-754 double comparison).
    pub fn ucomisd(&mut self, lhs: Xmm, rhs: Xmm) {
        self.emit_u8(0x66);
        self.emit_rex(false, lhs.is_ext(), false, rhs.is_ext(), false);
        self.emit_u8(0x0F);
        self.emit_u8(0x2E);
        self.emit_modrm_reg(lhs.low3(), rhs.low3());
    }
}

/// Owned executable x86-64 JIT code buffer (Unix `mmap`/`mprotect` or Windows `VirtualAlloc`/`VirtualProtect`).
pub struct X86JITBuffer {
    pub pointer: *mut c_void,
    pub byte_size: usize,
}

// SAFETY: Compiled JIT buffers are immutable RX code pages freed only on Drop.
unsafe impl Send for X86JITBuffer {}
// SAFETY: Compiled JIT buffers are immutable RX code pages safe for concurrent execution.
unsafe impl Sync for X86JITBuffer {}

#[cfg(all(target_arch = "x86_64", unix))]
mod unix_x86_jit {
    use std::ffi::c_void;

    pub const PROT_READ: i32 = 0x01;
    pub const PROT_WRITE: i32 = 0x02;
    pub const PROT_EXEC: i32 = 0x04;
    pub const MAP_PRIVATE: i32 = 0x02;
    #[cfg(target_os = "macos")]
    pub const MAP_ANONYMOUS: i32 = 0x1000;
    #[cfg(not(target_os = "macos"))]
    pub const MAP_ANONYMOUS: i32 = 0x20;
    pub const MAP_FAILED: *mut c_void = (-1isize) as *mut c_void;

    unsafe extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        pub fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
    }
}

#[cfg(all(target_arch = "x86_64", windows))]
mod windows_x86_jit {
    use std::ffi::c_void;

    pub const MEM_COMMIT: u32 = 0x0000_1000;
    pub const MEM_RESERVE: u32 = 0x0000_2000;
    pub const MEM_RELEASE: u32 = 0x0000_8000;
    pub const PAGE_READWRITE: u32 = 0x04;
    pub const PAGE_EXECUTE_READ: u32 = 0x20;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn VirtualAlloc(
            lp_address: *mut c_void,
            dw_size: usize,
            fl_allocation_type: u32,
            fl_protect: u32,
        ) -> *mut c_void;
        pub fn VirtualProtect(
            lp_address: *mut c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;
        pub fn VirtualFree(lp_address: *mut c_void, dw_size: usize, dw_free_type: u32) -> i32;
    }
}

impl X86JITBuffer {
    #[cfg(all(target_arch = "x86_64", unix))]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        let page_size = 4096usize;
        let alloc_size = bytes.len().div_ceil(page_size) * page_size;

        // SAFETY: Standard anonymous private RW mmap, copied into, then flipped strictly to RX (W^X).
        unsafe {
            let ptr = unix_x86_jit::mmap(
                std::ptr::null_mut(),
                alloc_size,
                unix_x86_jit::PROT_READ | unix_x86_jit::PROT_WRITE,
                unix_x86_jit::MAP_PRIVATE | unix_x86_jit::MAP_ANONYMOUS,
                -1,
                0,
            );
            if ptr.is_null() || ptr == unix_x86_jit::MAP_FAILED {
                return None;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            let rc = unix_x86_jit::mprotect(
                ptr,
                alloc_size,
                unix_x86_jit::PROT_READ | unix_x86_jit::PROT_EXEC,
            );
            if rc != 0 {
                unix_x86_jit::munmap(ptr, alloc_size);
                return None;
            }
            Some(Self {
                pointer: ptr,
                byte_size: alloc_size,
            })
        }
    }

    #[cfg(all(target_arch = "x86_64", windows))]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        let page_size = 4096usize;
        let alloc_size = bytes.len().div_ceil(page_size) * page_size;

        // SAFETY: Allocates RW memory via VirtualAlloc, copies machine code, then switches to RX (W^X).
        unsafe {
            let ptr = windows_x86_jit::VirtualAlloc(
                std::ptr::null_mut(),
                alloc_size,
                windows_x86_jit::MEM_COMMIT | windows_x86_jit::MEM_RESERVE,
                windows_x86_jit::PAGE_READWRITE,
            );
            if ptr.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            let mut old_protect = 0u32;
            let ok = windows_x86_jit::VirtualProtect(
                ptr,
                alloc_size,
                windows_x86_jit::PAGE_EXECUTE_READ,
                &mut old_protect,
            );
            if ok == 0 {
                windows_x86_jit::VirtualFree(ptr, 0, windows_x86_jit::MEM_RELEASE);
                return None;
            }
            Some(Self {
                pointer: ptr,
                byte_size: alloc_size,
            })
        }
    }

    #[cfg(not(all(target_arch = "x86_64", any(unix, windows))))]
    pub fn new(_bytes: &[u8]) -> Option<Self> {
        None
    }
}

impl Drop for X86JITBuffer {
    fn drop(&mut self) {
        #[cfg(all(target_arch = "x86_64", unix))]
        // SAFETY: `pointer` and `byte_size` were allocated via `mmap` in `X86JITBuffer::new`.
        unsafe {
            unix_x86_jit::munmap(self.pointer, self.byte_size);
        }

        #[cfg(all(target_arch = "x86_64", windows))]
        // SAFETY: `pointer` was allocated via `VirtualAlloc` in `X86JITBuffer::new`.
        unsafe {
            windows_x86_jit::VirtualFree(self.pointer, 0, windows_x86_jit::MEM_RELEASE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_core_x86_64_instructions_accurately() {
        let mut asm = X86Assembler::new();
        // push rbp (55); mov rbp, rsp (48 89 E5); add rax, rcx (48 01 C8); imul rax, r8 (49 0F AF C0); ret (C3)
        asm.push(Gpr::Rbp);
        asm.mov_rr(Gpr::Rbp, Gpr::Rsp);
        asm.add_rr(Gpr::Rax, Gpr::Rcx);
        asm.imul_rr(Gpr::Rax, Gpr::R8);
        asm.ret();
        assert_eq!(
            asm.bytes,
            vec![
                0x55, 0x48, 0x89, 0xE5, 0x48, 0x01, 0xC8, 0x49, 0x0F, 0xAF, 0xC0, 0xC3
            ]
        );
    }

    #[test]
    fn encodes_sib_for_rsp_and_r12_and_disp_for_rbp_and_r13() {
        let mut asm = X86Assembler::new();
        // mov rax, [rsp] => 48 8B 04 24
        asm.mov_rm(Gpr::Rax, Gpr::Rsp, 0);
        // mov rax, [r12 + 8] => 49 8B 44 24 08
        asm.mov_rm(Gpr::Rax, Gpr::R12, 8);
        // mov rax, [rbp] => 48 8B 45 00
        asm.mov_rm(Gpr::Rax, Gpr::Rbp, 0);
        // mov rax, [r13] => 49 8B 45 00
        asm.mov_rm(Gpr::Rax, Gpr::R13, 0);
        assert_eq!(
            asm.bytes,
            vec![
                0x48, 0x8B, 0x04, 0x24, // [rsp]
                0x49, 0x8B, 0x44, 0x24, 0x08, // [r12+8]
                0x48, 0x8B, 0x45, 0x00, // [rbp+0]
                0x49, 0x8B, 0x45, 0x00, // [r13+0]
            ]
        );
    }

    #[test]
    fn encodes_sse2_scalar_double_and_rel32_patching() {
        let mut asm = X86Assembler::new();
        let patch = asm.jcc_rel32(X86Cond::Eq); // 0F 84 rel32 (6 bytes)
        asm.addsd(Xmm::Xmm0, Xmm::Xmm1); // F2 0F 58 C1 (4 bytes)
        asm.ucomisd(Xmm::Xmm10, Xmm::Xmm11); // 66 45 0F 2E D3 (5 bytes)
        let target = asm.current_offset();
        asm.patch_rel32(patch, target);
        assert_eq!(
            asm.bytes,
            vec![
                0x0F, 0x84, 0x09, 0x00, 0x00, 0x00, // je +9
                0xF2, 0x0F, 0x58, 0xC1, // addsd xmm0, xmm1
                0x66, 0x45, 0x0F, 0x2E, 0xD3, // ucomisd xmm10, xmm11
            ]
        );
    }
}
