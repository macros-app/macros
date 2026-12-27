#![allow(dead_code)]

use std::ffi::c_void;

/// Pure-Rust ARM64 (AArch64) instruction encoder with zero C/LLVM dependencies.
pub struct ARM64Assembler {
    pub words: Vec<u32>,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reg {
    X0 = 0,
    X1 = 1,
    X2 = 2,
    X3 = 3,
    X4 = 4,
    X5 = 5,
    X6 = 6,
    X7 = 7,
    X8 = 8,
    X9 = 9,
    X10 = 10,
    X11 = 11,
    X12 = 12,
    X13 = 13,
    X14 = 14,
    X15 = 15,
    X16 = 16,
    X17 = 17,
    X18 = 18,
    X19 = 19,
    X20 = 20,
    X21 = 21,
    X22 = 22,
    X23 = 23,
    X24 = 24,
    X25 = 25,
    X26 = 26,
    X27 = 27,
    X28 = 28,
    X29 = 29,
    X30 = 30,
    SpOrZr = 31,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FPReg {
    D0 = 0,
    D1 = 1,
    D2 = 2,
    D3 = 3,
    D4 = 4,
    D5 = 5,
    D6 = 6,
    D7 = 7,
    D8 = 8,
    D9 = 9,
    D10 = 10,
    D11 = 11,
    D12 = 12,
    D13 = 13,
    D14 = 14,
    D15 = 15,
    D16 = 16,
    D17 = 17,
    D18 = 18,
    D19 = 19,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Eq = 0x0,
    Ne = 0x1,
    Mi = 0x4,
    Pl = 0x5,
    Vs = 0x6,
    Vc = 0x7,
    Hi = 0x8,
    Ls = 0x9,
    Ge = 0xA,
    Lt = 0xB,
    Gt = 0xC,
    Le = 0xD,
}

impl Condition {
    pub const fn inverted(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Mi => Self::Pl,
            Self::Pl => Self::Mi,
            Self::Vs => Self::Vc,
            Self::Vc => Self::Vs,
            Self::Hi => Self::Ls,
            Self::Ls => Self::Hi,
            Self::Ge => Self::Lt,
            Self::Lt => Self::Ge,
            Self::Gt => Self::Le,
            Self::Le => Self::Gt,
        }
    }
}

impl Default for ARM64Assembler {
    fn default() -> Self {
        Self::new()
    }
}

impl ARM64Assembler {
    pub fn new() -> Self {
        Self { words: Vec::new() }
    }

    pub fn current_word_index(&self) -> usize {
        self.words.len()
    }

    pub fn emit(&mut self, word: u32) -> usize {
        let idx = self.words.len();
        self.words.push(word);
        idx
    }

    pub fn movz(&mut self, rd: Reg, imm16: u16, shift: u32) {
        debug_assert!(shift < 4);
        self.emit(0xD280_0000 | (shift << 21) | ((imm16 as u32) << 5) | (rd as u32));
    }

    pub fn movk(&mut self, rd: Reg, imm16: u16, shift: u32) {
        debug_assert!(shift < 4);
        self.emit(0xF280_0000 | (shift << 21) | ((imm16 as u32) << 5) | (rd as u32));
    }

    pub fn movn(&mut self, rd: Reg, imm16: u16, shift: u32) {
        debug_assert!(shift < 4);
        self.emit(0x9280_0000 | (shift << 21) | ((imm16 as u32) << 5) | (rd as u32));
    }

    pub fn mov_imm64(&mut self, rd: Reg, value: u64) {
        let signed = value as i64;
        if (-65536..0).contains(&signed) {
            self.movn(rd, (!value & 0xFFFF) as u16, 0);
            return;
        }
        self.movz(rd, (value & 0xFFFF) as u16, 0);
        let p1 = ((value >> 16) & 0xFFFF) as u16;
        let p2 = ((value >> 32) & 0xFFFF) as u16;
        let p3 = ((value >> 48) & 0xFFFF) as u16;
        if p1 != 0 {
            self.movk(rd, p1, 1);
        }
        if p2 != 0 {
            self.movk(rd, p2, 2);
        }
        if p3 != 0 {
            self.movk(rd, p3, 3);
        }
    }

    pub fn mov(&mut self, rd: Reg, rm: Reg) {
        if rd == rm {
            return;
        }
        self.emit(0xAA00_03E0 | ((rm as u32) << 16) | (rd as u32));
    }

    pub fn add(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x8B00_0000 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn adds(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xAB00_0000 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn add_shifted_lsl(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        debug_assert!(shift < 64);
        self.emit(
            0x8B00_0000 | ((rm as u32) << 16) | (shift << 10) | ((rn as u32) << 5) | (rd as u32),
        );
    }

    pub fn sub(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xCB00_0000 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn subs(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xEB00_0000 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn mul(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x9B00_7C00 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn smulh(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x9B40_7C00 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn asr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        debug_assert!(shift < 64);
        self.emit(0x9340_FC00 | (shift << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn orr(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xAA00_0000 | ((rm as u32) << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn lsr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        debug_assert!(shift < 64);
        self.emit(0xD340_FC00 | (shift << 16) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn sbfx_low(&mut self, rd: Reg, rn: Reg, width: u32) {
        debug_assert!((1..=64).contains(&width));
        self.emit(0x9340_0000 | ((width - 1) << 10) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn ubfx_low(&mut self, rd: Reg, rn: Reg, width: u32) {
        debug_assert!((1..=64).contains(&width));
        self.emit(0xD340_0000 | ((width - 1) << 10) | ((rn as u32) << 5) | (rd as u32));
    }

    pub fn cmp(&mut self, rn: Reg, rm: Reg) {
        self.emit(0xEB00_001F | ((rm as u32) << 16) | ((rn as u32) << 5));
    }

    pub fn cset(&mut self, rd: Reg, cond: Condition) {
        self.emit(0x9A9F_07E0 | ((cond.inverted() as u32) << 12) | (rd as u32));
    }

    pub fn csel(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Condition) {
        self.emit(
            0x9A80_0000
                | ((rm as u32) << 16)
                | ((cond as u32) << 12)
                | ((rn as u32) << 5)
                | (rd as u32),
        );
    }

    // --- 64-bit Scalar Floating Point ---

    pub fn ldr_d(&mut self, dt: FPReg, rn: Reg, byte_offset: u16) {
        debug_assert!(byte_offset.is_multiple_of(8) && (byte_offset / 8) < 4096);
        self.emit(
            0xFD40_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | (dt as u32),
        );
    }

    pub fn str_d(&mut self, dt: FPReg, rn: Reg, byte_offset: u16) {
        debug_assert!(byte_offset.is_multiple_of(8) && (byte_offset / 8) < 4096);
        self.emit(
            0xFD00_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | (dt as u32),
        );
    }

    pub fn stp_d_offset(&mut self, dt1: FPReg, dt2: FPReg, rn: Reg, byte_offset: i16) {
        debug_assert!(byte_offset % 8 == 0 && (-512..=504).contains(&byte_offset));
        let imm7 = ((byte_offset / 8) as i32 as u32) & 0x7F;
        self.emit(
            0x6D00_0000 | (imm7 << 15) | ((dt2 as u32) << 10) | ((rn as u32) << 5) | (dt1 as u32),
        );
    }

    pub fn ldp_d_offset(&mut self, dt1: FPReg, dt2: FPReg, rn: Reg, byte_offset: i16) {
        debug_assert!(byte_offset % 8 == 0 && (-512..=504).contains(&byte_offset));
        let imm7 = ((byte_offset / 8) as i32 as u32) & 0x7F;
        self.emit(
            0x6D40_0000 | (imm7 << 15) | ((dt2 as u32) << 10) | ((rn as u32) << 5) | (dt1 as u32),
        );
    }

    pub fn fmov(&mut self, dd: FPReg, dn: FPReg) {
        if dd == dn {
            return;
        }
        self.emit(0x1E60_4000 | ((dn as u32) << 5) | (dd as u32));
    }

    pub fn fmov_from_x(&mut self, dd: FPReg, xn: Reg) {
        self.emit(0x9E67_0000 | ((xn as u32) << 5) | (dd as u32));
    }

    pub fn fadd(&mut self, dd: FPReg, dn: FPReg, dm: FPReg) {
        self.emit(0x1E60_2800 | ((dm as u32) << 16) | ((dn as u32) << 5) | (dd as u32));
    }

    pub fn fsub(&mut self, dd: FPReg, dn: FPReg, dm: FPReg) {
        self.emit(0x1E60_3800 | ((dm as u32) << 16) | ((dn as u32) << 5) | (dd as u32));
    }

    pub fn fmul(&mut self, dd: FPReg, dn: FPReg, dm: FPReg) {
        self.emit(0x1E60_0800 | ((dm as u32) << 16) | ((dn as u32) << 5) | (dd as u32));
    }

    pub fn fdiv(&mut self, dd: FPReg, dn: FPReg, dm: FPReg) {
        self.emit(0x1E60_1800 | ((dm as u32) << 16) | ((dn as u32) << 5) | (dd as u32));
    }

    pub fn fcmp(&mut self, dn: FPReg, dm: FPReg) {
        self.emit(0x1E60_2000 | ((dm as u32) << 16) | ((dn as u32) << 5));
    }

    pub fn fcmp_zero(&mut self, dn: FPReg) {
        self.emit(0x1E60_2008 | ((dn as u32) << 5));
    }

    // --- Memory Loads & Stores ---

    pub fn ldr(&mut self, rt: Reg, rn: Reg, byte_offset: u16) {
        debug_assert!(byte_offset.is_multiple_of(8) && (byte_offset / 8) < 4096);
        self.emit(
            0xF940_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | (rt as u32),
        );
    }

    pub fn str(&mut self, rt: Reg, rn: Reg, byte_offset: u16) {
        debug_assert!(byte_offset.is_multiple_of(8) && (byte_offset / 8) < 4096);
        self.emit(
            0xF900_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | (rt as u32),
        );
    }

    pub fn stp_pre_index(&mut self, rt1: Reg, rt2: Reg, rn: Reg, byte_offset: i16) {
        debug_assert!(byte_offset % 8 == 0 && (-512..=504).contains(&byte_offset));
        let imm7 = ((byte_offset / 8) as i32 as u32) & 0x7F;
        self.emit(
            0xA980_0000 | (imm7 << 15) | ((rt2 as u32) << 10) | ((rn as u32) << 5) | (rt1 as u32),
        );
    }

    pub fn ldp_post_index(&mut self, rt1: Reg, rt2: Reg, rn: Reg, byte_offset: i16) {
        debug_assert!(byte_offset % 8 == 0 && (-512..=504).contains(&byte_offset));
        let imm7 = ((byte_offset / 8) as i32 as u32) & 0x7F;
        self.emit(
            0xA8C0_0000 | (imm7 << 15) | ((rt2 as u32) << 10) | ((rn as u32) << 5) | (rt1 as u32),
        );
    }

    pub fn stp_offset(&mut self, rt1: Reg, rt2: Reg, rn: Reg, byte_offset: i16) {
        debug_assert!(byte_offset % 8 == 0 && (-512..=504).contains(&byte_offset));
        let imm7 = ((byte_offset / 8) as i32 as u32) & 0x7F;
        self.emit(
            0xA900_0000 | (imm7 << 15) | ((rt2 as u32) << 10) | ((rn as u32) << 5) | (rt1 as u32),
        );
    }

    pub fn ldp_offset(&mut self, rt1: Reg, rt2: Reg, rn: Reg, byte_offset: i16) {
        debug_assert!(byte_offset % 8 == 0 && (-512..=504).contains(&byte_offset));
        let imm7 = ((byte_offset / 8) as i32 as u32) & 0x7F;
        self.emit(
            0xA940_0000 | (imm7 << 15) | ((rt2 as u32) << 10) | ((rn as u32) << 5) | (rt1 as u32),
        );
    }

    // --- Control Flow ---

    pub fn b_cond(&mut self, cond: Condition, word_offset: i32) -> usize {
        let imm19 = (word_offset as u32) & 0x7_FFFF;
        self.emit(0x5400_0000 | (imm19 << 5) | (cond as u32))
    }

    pub fn cbz(&mut self, rt: Reg, word_offset: i32) -> usize {
        let imm19 = (word_offset as u32) & 0x7_FFFF;
        self.emit(0xB400_0000 | (imm19 << 5) | (rt as u32))
    }

    pub fn cbnz(&mut self, rt: Reg, word_offset: i32) -> usize {
        let imm19 = (word_offset as u32) & 0x7_FFFF;
        self.emit(0xB500_0000 | (imm19 << 5) | (rt as u32))
    }

    pub fn b(&mut self, word_offset: i32) -> usize {
        let imm26 = (word_offset as u32) & 0x03FF_FFFF;
        self.emit(0x1400_0000 | imm26)
    }

    pub fn bl(&mut self, word_offset: i32) -> usize {
        let imm26 = (word_offset as u32) & 0x03FF_FFFF;
        self.emit(0x9400_0000 | imm26)
    }

    pub fn patch_branch(&mut self, word_index: usize, target_word_index: usize) {
        let delta = (target_word_index as isize - word_index as isize) as i32;
        let old = self.words[word_index];
        let top6 = old >> 26;
        if top6 == 0x05 || top6 == 0x25 {
            let imm26 = (delta as u32) & 0x03FF_FFFF;
            self.words[word_index] = (old & 0xFC00_0000) | imm26;
        } else {
            let imm19 = (delta as u32) & 0x7_FFFF;
            self.words[word_index] = (old & 0xFF00_001F) | (imm19 << 5);
        }
    }

    pub fn ret(&mut self) {
        self.emit(0xD65F_03C0);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod darwin_jit {
    use std::ffi::{c_int, c_void};

    pub const PROT_READ: c_int = 0x01;
    pub const PROT_WRITE: c_int = 0x02;
    pub const PROT_EXEC: c_int = 0x04;
    pub const MAP_PRIVATE: c_int = 0x0002;
    pub const MAP_ANON: c_int = 0x1000;
    pub const MAP_JIT: c_int = 0x0800;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

    unsafe extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
        pub fn getpagesize() -> c_int;
        pub fn pthread_jit_write_protect_np(enabled: c_int);
        pub fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod linux_jit {
    use std::ffi::{c_int, c_void};

    pub const PROT_READ: c_int = 0x01;
    pub const PROT_WRITE: c_int = 0x02;
    pub const PROT_EXEC: c_int = 0x04;
    pub const MAP_PRIVATE: c_int = 0x0002;
    pub const MAP_ANONYMOUS: c_int = 0x0020;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

    unsafe extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        pub fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
        pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
        pub fn getpagesize() -> c_int;
        pub fn __clear_cache(start: *mut c_void, end: *mut c_void);
    }
}

/// Manages a page-aligned executable code region on ARM64 (macOS `MAP_JIT` & Linux `mprotect`).
pub struct ARM64JITBuffer {
    pub pointer: *mut c_void,
    pub capacity: usize,
    pub code_byte_count: usize,
}

// SAFETY: Compiled ARM64 JIT buffers are immutable RX code pages after construction and freed only on Drop.
unsafe impl Send for ARM64JITBuffer {}
// SAFETY: Compiled ARM64 JIT buffers are immutable RX code pages safe for concurrent execution.
unsafe impl Sync for ARM64JITBuffer {}

impl ARM64JITBuffer {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn new(words: &[u32]) -> Option<Self> {
        use darwin_jit::*;
        let byte_count = std::mem::size_of_val(words);
        // SAFETY: `getpagesize()` is a pure libSystem query with no preconditions.
        let page_size = unsafe { getpagesize() }.max(4096) as usize;
        let alloc_size = byte_count.div_ceil(page_size).max(1) * page_size;

        // SAFETY: Anonymous MAP_JIT mapping on macOS arm64; MAP_FAILED is checked below.
        let raw = unsafe {
            mmap(
                std::ptr::null_mut(),
                alloc_size,
                PROT_READ | PROT_WRITE | PROT_EXEC,
                MAP_PRIVATE | MAP_ANON | MAP_JIT,
                -1,
                0,
            )
        };
        if raw.is_null() || raw == MAP_FAILED {
            return None;
        }

        // SAFETY: Toggle W^X write permission for this thread, copy `byte_count <= alloc_size`
        // bytes of AArch64 machine words into the mapped region, flush icache, then restore RX.
        unsafe {
            pthread_jit_write_protect_np(0);
            std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, raw as *mut u8, byte_count);
            sys_icache_invalidate(raw, byte_count);
            pthread_jit_write_protect_np(1);
        }

        Some(Self {
            pointer: raw,
            capacity: alloc_size,
            code_byte_count: byte_count,
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn new(words: &[u32]) -> Option<Self> {
        use linux_jit::*;
        let byte_count = std::mem::size_of_val(words);
        // SAFETY: `getpagesize()` is a pure libc query with no preconditions.
        let page_size = unsafe { getpagesize() }.max(4096) as usize;
        let alloc_size = byte_count.div_ceil(page_size).max(1) * page_size;

        // SAFETY: Anonymous RW mapping; MAP_FAILED is checked below before writing.
        let raw = unsafe {
            mmap(
                std::ptr::null_mut(),
                alloc_size,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if raw.is_null() || raw == MAP_FAILED {
            return None;
        }

        // SAFETY: `byte_count <= alloc_size`; copy machine words, switch W^X to RX, and flush icache.
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, raw as *mut u8, byte_count);
            if mprotect(raw, alloc_size, PROT_READ | PROT_EXEC) != 0 {
                munmap(raw, alloc_size);
                return None;
            }
            __clear_cache(raw, (raw as *mut u8).add(byte_count).cast::<c_void>());
        }

        Some(Self {
            pointer: raw,
            capacity: alloc_size,
            code_byte_count: byte_count,
        })
    }

    #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "linux"))))]
    pub fn new(_words: &[u32]) -> Option<Self> {
        None
    }
}

impl Drop for ARM64JITBuffer {
    fn drop(&mut self) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            if !self.pointer.is_null() {
                // SAFETY: `self.pointer` and `self.capacity` came from `mmap` in `ARM64JITBuffer::new`.
                unsafe {
                    darwin_jit::munmap(self.pointer, self.capacity);
                }
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if !self.pointer.is_null() {
                // SAFETY: `self.pointer` and `self.capacity` came from `mmap` in `ARM64JITBuffer::new`.
                unsafe {
                    linux_jit::munmap(self.pointer, self.capacity);
                }
            }
        }
    }
}
