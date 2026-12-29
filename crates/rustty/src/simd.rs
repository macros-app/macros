//! SIMD-accelerated byte scanners for [`VtParser`](crate::VtParser):
//! - Printable ASCII ground scanner (`0x20..=0x7E`) using NEON on aarch64, AVX2/SSE2 on x86_64,
//!   and portable 64-bit SWAR fallback.
//! - Non-control UTF-8 ground scanner (`b >= 0x20 && b != 0x7F`) for bulk UTF-8 validation.
//! - Vectorized string-state terminator search (`ESC`, `BEL`, `CAN`, `SUB`) via `memchr`.

/// Returns the length of the leading prefix of `bytes` whose bytes are all printable ASCII
/// (`0x20..=0x7E`).
#[inline]
pub fn scan_printable_ascii(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on all aarch64 targets.
        unsafe { scan_printable_ascii_neon(bytes) }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was checked at runtime above.
            return unsafe { scan_printable_ascii_avx2(bytes) };
        }
        // SAFETY: SSE2 is mandatory on all x86_64 targets.
        unsafe { scan_printable_ascii_sse2(bytes) }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scan_printable_ascii_swar(bytes)
    }
}

/// Returns the length of the leading prefix of `bytes` containing no C0 controls (`< 0x20`)
/// and no `DEL` (`0x7F`). Used to fast-path contiguous UTF-8 text in `Ground` state.
#[inline]
pub fn scan_non_control(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on all aarch64 targets.
        unsafe { scan_non_control_neon(bytes) }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was checked at runtime above.
            return unsafe { scan_non_control_avx2(bytes) };
        }
        // SAFETY: SSE2 is mandatory on all x86_64 targets.
        unsafe { scan_non_control_sse2(bytes) }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scan_non_control_scalar(bytes)
    }
}

/// Finds the first byte index of an OSC string terminator/abort (`ESC=0x1B`, `BEL=0x07`,
/// `CAN=0x18`, or `SUB=0x1A`), or `bytes.len()` if none occur.
#[inline]
pub fn find_osc_special(bytes: &[u8]) -> usize {
    let first_term = memchr::memchr2(0x1B, 0x07, bytes).unwrap_or(bytes.len());
    memchr::memchr2(0x18, 0x1A, &bytes[..first_term]).unwrap_or(first_term)
}

/// Finds the first byte index of a DCS/APC/SOS/PM string terminator/abort (`ESC=0x1B`,
/// `CAN=0x18`, or `SUB=0x1A`), or `bytes.len()` if none occur.
#[inline]
pub fn find_st_special(bytes: &[u8]) -> usize {
    memchr::memchr3(0x1B, 0x18, 0x1A, bytes).unwrap_or(bytes.len())
}

#[inline]
fn scan_printable_ascii_scalar(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if !(0x20..=0x7E).contains(&b) {
            break;
        }
        i += 1;
    }
    i
}

#[inline]
fn scan_non_control_scalar_from(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x20 || b == 0x7F {
            break;
        }
        i += 1;
    }
    i
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[inline]
fn scan_non_control_scalar(bytes: &[u8]) -> usize {
    scan_non_control_scalar_from(bytes, 0)
}

/// Portable 64-bit SWAR scanner for printable ASCII (`0x20..=0x7E`), processing 8 bytes/iter.
#[allow(dead_code)]
#[inline]
pub(crate) fn scan_printable_ascii_swar(bytes: &[u8]) -> usize {
    let len = bytes.len();
    let mut i = 0;
    const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
    const SPACES: u64 = 0x2020_2020_2020_2020;
    const ONES: u64 = 0x0101_0101_0101_0101;
    while i + 8 <= len {
        let w = u64::from_ne_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]);
        // Non-ASCII (>= 0x80) OR control (< 0x20, wraps high bit on sub 0x20) OR DEL (0x7F, wraps high bit on add 1).
        let bad = (w & HIGH_BITS)
            | (w.wrapping_sub(SPACES) & HIGH_BITS)
            | (w.wrapping_add(ONES) & HIGH_BITS);
        if bad != 0 {
            return scan_printable_ascii_scalar(bytes, i);
        }
        i += 8;
    }
    scan_printable_ascii_scalar(bytes, i)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn scan_printable_ascii_neon(bytes: &[u8]) -> usize {
    use std::arch::aarch64::{
        vcgeq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8,
        vshrn_n_u16, vsubq_u8,
    };

    let len = bytes.len();
    let mut i = 0;
    let lo = vdupq_n_u8(0x20);
    let span = vdupq_n_u8(0x5F); // 0x7F - 0x20
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len` guarantees 16 readable bytes at `bytes.as_ptr().add(i)`.
        let v = unsafe { vld1q_u8(bytes.as_ptr().add(i)) };
        // Wrapping `(b - 0x20) >= 0x5F` is true iff `b < 0x20 || b >= 0x7F`.
        let shifted = vsubq_u8(v, lo);
        let bad = vcgeq_u8(shifted, span);
        // Narrow 16 byte masks (`0x00`/`0xFF`) into 16 4-bit nibbles inside a single `u64`.
        let nibbles = vshrn_n_u16(vreinterpretq_u16_u8(bad), 4);
        let mask = vget_lane_u64(vreinterpret_u64_u8(nibbles), 0);
        if mask != 0 {
            #[cfg(target_endian = "little")]
            {
                return i + (mask.trailing_zeros() as usize >> 2);
            }
            #[cfg(target_endian = "big")]
            {
                return scan_printable_ascii_scalar(bytes, i);
            }
        }
        i += 16;
    }
    scan_printable_ascii_scalar(bytes, i)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn scan_non_control_neon(bytes: &[u8]) -> usize {
    use std::arch::aarch64::{
        vceqq_u8, vcltq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8, vreinterpret_u64_u8,
        vreinterpretq_u16_u8, vshrn_n_u16,
    };

    let len = bytes.len();
    let mut i = 0;
    let lo = vdupq_n_u8(0x20);
    let del = vdupq_n_u8(0x7F);
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len` guarantees 16 readable bytes at `bytes.as_ptr().add(i)`.
        let v = unsafe { vld1q_u8(bytes.as_ptr().add(i)) };
        let bad = vorrq_u8(vcltq_u8(v, lo), vceqq_u8(v, del));
        let nibbles = vshrn_n_u16(vreinterpretq_u16_u8(bad), 4);
        let mask = vget_lane_u64(vreinterpret_u64_u8(nibbles), 0);
        if mask != 0 {
            #[cfg(target_endian = "little")]
            {
                return i + (mask.trailing_zeros() as usize >> 2);
            }
            #[cfg(target_endian = "big")]
            {
                return scan_non_control_scalar_from(bytes, i);
            }
        }
        i += 16;
    }
    scan_non_control_scalar_from(bytes, i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
#[allow(clippy::cast_ptr_alignment)]
unsafe fn scan_printable_ascii_sse2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_cmpgt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8,
    };

    let len = bytes.len();
    let mut i = 0;
    let lo = _mm_set1_epi8(0x20);
    let del = _mm_set1_epi8(0x7F);
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len` guarantees 16 readable bytes (unaligned load).
        let v = unsafe { _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i) };
        // Signed `0x20 > v` matches both `0x00..=0x1F` and `0x80..=0xFF` (negative as i8).
        let bad = _mm_or_si128(_mm_cmpgt_epi8(lo, v), _mm_cmpeq_epi8(v, del));
        let mask = _mm_movemask_epi8(bad) as u32;
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 16;
    }
    scan_printable_ascii_scalar(bytes, i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::cast_ptr_alignment)]
unsafe fn scan_printable_ascii_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm256_or_si256, _mm256_set1_epi8,
    };

    let len = bytes.len();
    let mut i = 0;
    let lo = _mm256_set1_epi8(0x20);
    let del = _mm256_set1_epi8(0x7F);
    while i + 32 <= len {
        // SAFETY: `i + 32 <= len` guarantees 32 readable bytes (unaligned load).
        let v = unsafe { _mm256_loadu_si256(bytes.as_ptr().add(i) as *const __m256i) };
        let bad = _mm256_or_si256(_mm256_cmpgt_epi8(lo, v), _mm256_cmpeq_epi8(v, del));
        let mask = _mm256_movemask_epi8(bad) as u32;
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 32;
    }
    if i + 16 <= len {
        // SAFETY: SSE2 is mandatory on x86_64.
        return i + unsafe { scan_printable_ascii_sse2(&bytes[i..]) };
    }
    scan_printable_ascii_scalar(bytes, i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
#[allow(clippy::cast_ptr_alignment)]
unsafe fn scan_non_control_sse2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_cmpgt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8, _mm_xor_si128,
    };

    let len = bytes.len();
    let mut i = 0;
    // Flip sign bit (`^ 0x80`) to perform unsigned `< 0x20` using signed `_mm_cmpgt_epi8`.
    let sign_flip = _mm_set1_epi8(0x80u8 as i8);
    let lo_biased = _mm_set1_epi8((0x20u8 ^ 0x80u8) as i8);
    let del = _mm_set1_epi8(0x7F);
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len` guarantees 16 readable bytes (unaligned load).
        let v = unsafe { _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i) };
        let v_biased = _mm_xor_si128(v, sign_flip);
        let bad = _mm_or_si128(_mm_cmpgt_epi8(lo_biased, v_biased), _mm_cmpeq_epi8(v, del));
        let mask = _mm_movemask_epi8(bad) as u32;
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 16;
    }
    scan_non_control_scalar_from(bytes, i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::cast_ptr_alignment)]
unsafe fn scan_non_control_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_xor_si256,
    };

    let len = bytes.len();
    let mut i = 0;
    let sign_flip = _mm256_set1_epi8(0x80u8 as i8);
    let lo_biased = _mm256_set1_epi8((0x20u8 ^ 0x80u8) as i8);
    let del = _mm256_set1_epi8(0x7F);
    while i + 32 <= len {
        // SAFETY: `i + 32 <= len` guarantees 32 readable bytes (unaligned load).
        let v = unsafe { _mm256_loadu_si256(bytes.as_ptr().add(i) as *const __m256i) };
        let v_biased = _mm256_xor_si256(v, sign_flip);
        let bad = _mm256_or_si256(
            _mm256_cmpgt_epi8(lo_biased, v_biased),
            _mm256_cmpeq_epi8(v, del),
        );
        let mask = _mm256_movemask_epi8(bad) as u32;
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 32;
    }
    if i + 16 <= len {
        // SAFETY: SSE2 is mandatory on x86_64.
        return i + unsafe { scan_non_control_sse2(&bytes[i..]) };
    }
    scan_non_control_scalar_from(bytes, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_printable_ascii_matches_scalar_across_all_bytes_and_alignments() {
        for bad_byte in 0u8..=255 {
            let expected_bad = !(0x20..=0x7E).contains(&bad_byte);
            for pos in 0..=40 {
                let mut buf = vec![b'A'; 48];
                buf[pos] = bad_byte;
                let got = scan_printable_ascii(&buf);
                let expected = if expected_bad { pos } else { buf.len() };
                assert_eq!(got, expected, "bad_byte=0x{bad_byte:02X}, pos={pos}");
                assert_eq!(
                    scan_printable_ascii_swar(&buf),
                    expected,
                    "swar mismatch bad_byte=0x{bad_byte:02X}, pos={pos}"
                );
            }
        }
    }

    #[test]
    fn simd_non_control_matches_scalar_across_all_bytes_and_alignments() {
        for bad_byte in 0u8..=255 {
            let expected_bad = bad_byte < 0x20 || bad_byte == 0x7F;
            for pos in 0..=40 {
                let mut buf = vec![0xE2; 48];
                buf[pos] = bad_byte;
                let got = scan_non_control(&buf);
                let expected = if expected_bad { pos } else { buf.len() };
                assert_eq!(got, expected, "bad_byte=0x{bad_byte:02X}, pos={pos}");
            }
        }
    }

    #[test]
    fn string_terminator_scanners_find_all_special_bytes() {
        assert_eq!(find_osc_special(b"hello\x07world"), 5);
        assert_eq!(find_osc_special(b"hello\x1b\\world"), 5);
        assert_eq!(find_osc_special(b"hello\x18world"), 5);
        assert_eq!(find_osc_special(b"hello\x1aworld"), 5);
        assert_eq!(find_osc_special(b"plain payload"), 13);

        assert_eq!(find_st_special(b"hello\x07world"), 11);
        assert_eq!(find_st_special(b"hello\x1b\\world"), 5);
        assert_eq!(find_st_special(b"hello\x18world"), 5);
        assert_eq!(find_st_special(b"hello\x1aworld"), 5);
    }
}
