//! Fast, zero-dependency FxHash implementation for internal hot-path lookup tables
//! (`StyleTable`, compaction ID maps) where cryptographic collision resistance is unnecessary.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Debug, Default, Clone)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline(always)]
    fn mix_word(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_SEED);
    }
}

impl Hasher for FxHasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let (head, tail) = bytes.split_at(8);
            self.mix_word(u64::from_ne_bytes(head.try_into().unwrap()));
            bytes = tail;
        }
        if bytes.len() >= 4 {
            let (head, tail) = bytes.split_at(4);
            self.mix_word(u64::from(u32::from_ne_bytes(head.try_into().unwrap())));
            bytes = tail;
        }
        if bytes.len() >= 2 {
            let (head, tail) = bytes.split_at(2);
            self.mix_word(u64::from(u16::from_ne_bytes(head.try_into().unwrap())));
            bytes = tail;
        }
        if let Some(&b) = bytes.first() {
            self.mix_word(u64::from(b));
        }
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.mix_word(u64::from(i));
    }

    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        self.mix_word(u64::from(i));
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.mix_word(u64::from(i));
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.mix_word(i);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.mix_word(i as u64);
    }
}

pub(crate) type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub(crate) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
