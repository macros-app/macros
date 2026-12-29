use std::collections::HashMap;
use std::io::Read;

use crate::frontend::{SchemeError, SchemeResult};
use crate::runtime::VM;
use crate::value::heap_objects::{ControlPrimitiveKind, HashMapObject, HeapObject, NativeArity};
use crate::value::{BigInt, Value};

pub fn install(vm: &mut VM) {
    install_encodings_and_utils(vm);
    install_hashing_and_hmac(vm);
    install_aead(vm);
    install_ed25519(vm);
}

fn extract_bytes(value: Value, vm: &VM, context: &str) -> SchemeResult<Vec<u8>> {
    if let Some(bv) = vm.heap.as_bytevector(value) {
        return Ok(bv.clone());
    }
    if let Some(s) = vm.heap.as_string(value) {
        return Ok(s.as_bytes().to_vec());
    }
    Err(SchemeError::type_err(
        "string or bytevector",
        vm.type_name(value),
        Some(context),
        vm.current_span(),
    ))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes_to_hex(bytes)
}

pub fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    hex_to_bytes(hex)
}

pub fn base64_encode(data: &[u8], url_safe: bool, pad: bool) -> String {
    base64_encode_impl(data, url_safe, pad)
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    base64_decode_impl(input)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0F) as usize]);
    }
    String::from_utf8(out).unwrap_or_default()
}

fn hex_to_bytes(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        out.push((nibble(chunk[0])? << 4) | nibble(chunk[1])?);
    }
    Some(out)
}

fn base64_encode_impl(data: &[u8], url_safe: bool, pad: bool) -> String {
    let table: &[u8] = if url_safe {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(table[((n >> 18) & 0x3F) as usize] as char);
        out.push(table[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(table[((n >> 6) & 0x3F) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(table[(n & 0x3F) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn base64_decode_impl(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\n' | b'\r' | b'\t'))
        .collect();
    let val = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let trimmed = bytes.as_slice();
    let trimmed = trimmed
        .strip_suffix(b"==")
        .or_else(|| trimmed.strip_suffix(b"="))
        .unwrap_or(trimmed);
    if trimmed.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut i = 0;
    while i < trimmed.len() {
        let rem = trimmed.len() - i;
        let a = val(trimmed[i])? as u32;
        let b = val(trimmed[i + 1])? as u32;
        if rem >= 4 {
            let c = val(trimmed[i + 2])? as u32;
            let d = val(trimmed[i + 3])? as u32;
            let n = (a << 18) | (b << 12) | (c << 6) | d;
            out.push((n >> 16) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
            out.push((n & 0xFF) as u8);
            i += 4;
        } else if rem == 3 {
            let c = val(trimmed[i + 2])? as u32;
            let n = (a << 18) | (b << 12) | (c << 6);
            out.push((n >> 16) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
            i += 3;
        } else {
            let n = (a << 18) | (b << 12);
            out.push((n >> 16) as u8);
            i += 2;
        }
    }
    Some(out)
}

fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
        f.read_exact(buf)
            .map_err(|e| format!("failed to read OS randomness: {e}"))
    }
    #[cfg(windows)]
    {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                h_algorithm: *mut std::ffi::c_void,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            // SAFETY: Passes a valid writable slice pointer and length to Windows BCryptGenRandom.
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status != 0 {
                return Err(format!(
                    "BCryptGenRandom failed with NTSTATUS 0x{status:08x}"
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buf;
        Err("OS CSPRNG unsupported on this target".to_string())
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn install_encodings_and_utils(vm: &mut VM) {
    vm.register_native(
        "base64-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "base64-encode")?;
            let s = base64_encode_impl(&data, false, true);
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );
    vm.register_native(
        "base64-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "base64-decode")?;
            let bytes = base64_decode_impl(&s)
                .ok_or_else(|| vm.runtime_error("base64-decode: invalid base64 input"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    vm.register_native(
        "base64url-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "base64url-encode")?;
            let s = base64_encode_impl(&data, true, false);
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );
    vm.register_native(
        "base64url-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "base64url-decode")?;
            let bytes = base64_decode_impl(&s)
                .ok_or_else(|| vm.runtime_error("base64url-decode: invalid base64url input"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    vm.register_native(
        "hex-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "hex-encode")?;
            let s = bytes_to_hex(&data);
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );
    vm.register_native(
        "hex-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "hex-decode")?;
            let bytes = hex_to_bytes(&s)
                .ok_or_else(|| vm.runtime_error("hex-decode: invalid hex string"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    vm.register_native(
        "constant-time-equal?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = extract_bytes(args[0], vm, "constant-time-equal?")?;
            let b = extract_bytes(args[1], vm, "constant-time-equal?")?;
            Ok(Value::from_bool(ct_eq(&a, &b)))
        },
    );
    vm.register_native(
        "crypto-random-bytes",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(count) = vm.heap.int_value(args[0]) else {
                return Err(SchemeError::type_err(
                    "integer in 0..1048576",
                    vm.type_name(args[0]),
                    Some("crypto-random-bytes"),
                    vm.current_span(),
                ));
            };
            if !(0..=1_048_576).contains(&count) {
                return Err(SchemeError::type_err(
                    "integer in 0..1048576",
                    vm.type_name(args[0]),
                    Some("crypto-random-bytes"),
                    vm.current_span(),
                ));
            }
            vm.reserve_memory_budget(32usize.saturating_add(count as usize), &[])?;
            let mut bytes = vec![0u8; count as usize];
            fill_os_random(&mut bytes)
                .map_err(|e| vm.runtime_error(format!("crypto-random-bytes: {e}")))?;
            vm.alloc_bytevector(bytes)
        },
    );
}

// ============================================================================
// SHA-256 / SHA-384 / SHA-512 & HMAC-SHA256 (FIPS 180-4 / RFC 2104)
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, &word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

fn sha512_core(data: &[u8], init: [u64; 8]) -> [u64; 8] {
    let mut h = init;
    let bit_len = (data.len() as u128) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 128) != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u64; 80];
    for chunk in msg.as_chunks::<128>().0 {
        for i in 0..16 {
            w[i] = u64::from_be_bytes(chunk[8 * i..8 * i + 8].try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h
}

pub fn sha384(data: &[u8]) -> [u8; 48] {
    let h = sha512_core(
        data,
        [
            0xcbbb9d5dc1059ed8,
            0x629a292a367cd507,
            0x9159015a3070dd17,
            0x152fecd8f70e5939,
            0x67332667ffc00b31,
            0x8eb44a8768581511,
            0xdb0c2e0d64f98fa7,
            0x47b5481dbefa4fa4,
        ],
    );
    let mut out = [0u8; 48];
    for (i, &w) in h[..6].iter().enumerate() {
        out[8 * i..8 * i + 8].copy_from_slice(&w.to_be_bytes());
    }
    out
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    let h = sha512_core(
        data,
        [
            0x6a09e667f3bcc908,
            0xbb67ae8584caa73b,
            0x3c6ef372fe94f82b,
            0xa54ff53a5f1d36f1,
            0x510e527fade682d1,
            0x9b05688c2b3e6c1f,
            0x1f83d9abfb41bd6b,
            0x5be0cd19137e2179,
        ],
    );
    let mut out = [0u8; 64];
    for (i, &w) in h.iter().enumerate() {
        out[8 * i..8 * i + 8].copy_from_slice(&w.to_be_bytes());
    }
    out
}

pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block_key = [0u8; 64];
    if key.len() > 64 {
        block_key[..32].copy_from_slice(&sha256(key));
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    for &b in &block_key {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);

    let mut outer = Vec::with_capacity(64 + 32);
    for &b in &block_key {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn install_hashing_and_hmac(vm: &mut VM) {
    vm.register_native(
        "sha256",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "sha256")?;
            let hex = bytes_to_hex(&sha256(&data));
            vm.alloc_with_gc(|h| h.make_string(hex.clone()))
        },
    );
    vm.register_native(
        "sha256-bytes",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "sha256-bytes")?;
            let digest = sha256(&data).to_vec();
            vm.alloc_with_gc(|h| h.make_bytevector(digest.clone()))
        },
    );
    vm.register_native(
        "sha384",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "sha384")?;
            let hex = bytes_to_hex(&sha384(&data));
            vm.alloc_with_gc(|h| h.make_string(hex.clone()))
        },
    );
    vm.register_native(
        "sha512",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "sha512")?;
            let hex = bytes_to_hex(&sha512(&data));
            vm.alloc_with_gc(|h| h.make_string(hex.clone()))
        },
    );
    vm.register_native(
        "hmac-sha256",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = extract_bytes(args[0], vm, "hmac-sha256")?;
            let msg = extract_bytes(args[1], vm, "hmac-sha256")?;
            let hex = bytes_to_hex(&hmac_sha256(&key, &msg));
            vm.alloc_with_gc(|h| h.make_string(hex.clone()))
        },
    );
    vm.register_native(
        "hmac-sha256-bytes",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = extract_bytes(args[0], vm, "hmac-sha256-bytes")?;
            let msg = extract_bytes(args[1], vm, "hmac-sha256-bytes")?;
            let mac = hmac_sha256(&key, &msg).to_vec();
            vm.alloc_with_gc(|h| h.make_bytevector(mac.clone()))
        },
    );
}

// ============================================================================
// ChaCha20-Poly1305 AEAD (RFC 8439)
// ============================================================================

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] ^= s[a];
    s[d] = s[d].rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] ^= s[c];
    s[b] = s[b].rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x61707865;
    state[1] = 0x3320646e;
    state[2] = 0x79622d32;
    state[3] = 0x6b206574;
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().unwrap());
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes(nonce[4 * i..4 * i + 4].try_into().unwrap());
    }
    let mut work = state;
    for _ in 0..10 {
        quarter_round(&mut work, 0, 4, 8, 12);
        quarter_round(&mut work, 1, 5, 9, 13);
        quarter_round(&mut work, 2, 6, 10, 14);
        quarter_round(&mut work, 3, 7, 11, 15);
        quarter_round(&mut work, 0, 5, 10, 15);
        quarter_round(&mut work, 1, 6, 11, 12);
        quarter_round(&mut work, 2, 7, 8, 13);
        quarter_round(&mut work, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        let w = work[i].wrapping_add(state[i]);
        out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], mut counter: u32, nonce: &[u8; 12], input: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; input.len()];
    for (chunk_in, chunk_out) in input.chunks(64).zip(out.chunks_mut(64)) {
        let ks = chacha20_block(key, counter, nonce);
        counter = counter.wrapping_add(1);
        for i in 0..chunk_in.len() {
            chunk_out[i] = chunk_in[i] ^ ks[i];
        }
    }
    out
}

fn poly1305_mac(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let mut r_bytes = [0u8; 16];
    r_bytes.copy_from_slice(&key[0..16]);
    r_bytes[3] &= 15;
    r_bytes[7] &= 15;
    r_bytes[11] &= 15;
    r_bytes[15] &= 15;
    r_bytes[4] &= 252;
    r_bytes[8] &= 252;
    r_bytes[12] &= 252;

    let r = BigInt::from_u128(u128::from_le_bytes(r_bytes));
    let s = BigInt::from_u128(u128::from_le_bytes(key[16..32].try_into().unwrap()));
    let p = &BigInt::one().shl_bits(130) - &BigInt::from_i64(5);

    let mut acc = BigInt::zero();
    for chunk in msg.chunks(16) {
        let mut block = [0u8; 17];
        block[..chunk.len()].copy_from_slice(chunk);
        block[chunk.len()] = 1;
        let lo = u128::from_le_bytes(block[..16].try_into().unwrap());
        let mut n = BigInt::from_u128(lo);
        if block[16] != 0 {
            n = &n + &BigInt::one().shl_bits(128);
        }
        acc = &(&(&acc + &n) * &r) % &p;
    }
    let total = &acc + &s;
    let mut out = [0u8; 16];
    let hex = total.to_string_radix(16);
    let padded = if hex.len() % 2 == 1 {
        format!("0{hex}")
    } else {
        hex
    };
    let be = hex_to_bytes(&padded).unwrap_or_default();
    for (i, &b) in be.iter().rev().take(16).enumerate() {
        out[i] = b;
    }
    out
}

fn chacha20_poly1305_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let otk_block = chacha20_block(key, 0, nonce);
    let otk: [u8; 32] = otk_block[..32].try_into().unwrap();
    let mut mac_data = Vec::with_capacity(aad.len() + ct.len() + 48);
    mac_data.extend_from_slice(aad);
    while !mac_data.len().is_multiple_of(16) {
        mac_data.push(0);
    }
    mac_data.extend_from_slice(ct);
    while !mac_data.len().is_multiple_of(16) {
        mac_data.push(0);
    }
    mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac_data.extend_from_slice(&(ct.len() as u64).to_le_bytes());
    poly1305_mac(&otk, &mac_data)
}

pub fn chacha20_poly1305_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    plaintext: &[u8],
    aad: &[u8],
) -> Vec<u8> {
    let ct = chacha20_xor(key, 1, nonce, plaintext);
    let tag = chacha20_poly1305_tag(key, nonce, aad, &ct);
    let mut combined = Vec::with_capacity(12 + ct.len() + 16);
    combined.extend_from_slice(nonce);
    combined.extend_from_slice(&ct);
    combined.extend_from_slice(&tag);
    combined
}

pub fn chacha20_poly1305_open(key: &[u8; 32], combined: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if combined.len() < 28 {
        return None;
    }
    let nonce: [u8; 12] = combined[..12].try_into().unwrap();
    let ct = &combined[12..combined.len() - 16];
    let tag = &combined[combined.len() - 16..];
    let expected = chacha20_poly1305_tag(key, &nonce, aad, ct);
    if !ct_eq(tag, &expected) {
        return None;
    }
    Some(chacha20_xor(key, 1, &nonce, ct))
}

// ============================================================================
// AES-128/192/256 + GCM AEAD (FIPS 197 / NIST SP 800-38D)
// ============================================================================

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const AES_RCON: [u8; 11] = [
    0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36,
];

struct AesKey {
    round_keys: Vec<[u8; 16]>,
}

impl AesKey {
    fn new(key: &[u8]) -> Option<Self> {
        let (nk, nr) = match key.len() {
            16 => (4usize, 10usize),
            24 => (6, 12),
            32 => (8, 14),
            _ => return None,
        };
        let total_words = 4 * (nr + 1);
        let mut w = vec![[0u8; 4]; total_words];
        for i in 0..nk {
            w[i].copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        for i in nk..total_words {
            let mut temp = w[i - 1];
            if i % nk == 0 {
                temp = [
                    AES_SBOX[temp[1] as usize] ^ AES_RCON[i / nk],
                    AES_SBOX[temp[2] as usize],
                    AES_SBOX[temp[3] as usize],
                    AES_SBOX[temp[0] as usize],
                ];
            } else if nk > 6 && i % nk == 4 {
                for b in &mut temp {
                    *b = AES_SBOX[*b as usize];
                }
            }
            for j in 0..4 {
                w[i][j] = w[i - nk][j] ^ temp[j];
            }
        }
        let mut round_keys = Vec::with_capacity(nr + 1);
        for r in 0..=nr {
            let mut rk = [0u8; 16];
            for c in 0..4 {
                rk[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
            }
            round_keys.push(rk);
        }
        Some(Self { round_keys })
    }

    fn encrypt_block(&self, input: &[u8; 16]) -> [u8; 16] {
        let mut s = *input;
        let nr = self.round_keys.len() - 1;
        for i in 0..16 {
            s[i] ^= self.round_keys[0][i];
        }
        for round_key in &self.round_keys[1..nr] {
            for b in &mut s {
                *b = AES_SBOX[*b as usize];
            }
            // ShiftRows
            s = [
                s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
                s[1], s[6], s[11],
            ];
            // MixColumns
            for c in 0..4 {
                let i = 4 * c;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                let x = |v: u8| -> u8 { (v << 1) ^ (if (v & 0x80) != 0 { 0x1b } else { 0 }) };
                s[i] = x(a0) ^ x(a1) ^ a1 ^ a2 ^ a3;
                s[i + 1] = a0 ^ x(a1) ^ x(a2) ^ a2 ^ a3;
                s[i + 2] = a0 ^ a1 ^ x(a2) ^ x(a3) ^ a3;
                s[i + 3] = x(a0) ^ a0 ^ a1 ^ a2 ^ x(a3);
            }
            for i in 0..16 {
                s[i] ^= round_key[i];
            }
        }
        for b in &mut s {
            *b = AES_SBOX[*b as usize];
        }
        s = [
            s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
            s[1], s[6], s[11],
        ];
        for i in 0..16 {
            s[i] ^= self.round_keys[nr][i];
        }
        s
    }
}

fn gf128_mul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if ((x >> (127 - i)) & 1) != 0 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb != 0 {
            v ^= 0xE100_0000_0000_0000_0000_0000_0000_0000u128;
        }
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = 0u128;
    let mut feed = |data: &[u8]| {
        for chunk in data.chunks(16) {
            let mut block = [0u8; 16];
            block[..chunk.len()].copy_from_slice(chunk);
            y = gf128_mul(y ^ u128::from_be_bytes(block), h);
        }
    };
    feed(aad);
    feed(ct);
    let mut len_block = [0u8; 16];
    len_block[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    len_block[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
    gf128_mul(y ^ u128::from_be_bytes(len_block), h)
}

fn aes_gcm_ctr(aes: &AesKey, j0: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; data.len()];
    let mut ctr = *j0;
    for (chunk_in, chunk_out) in data.chunks(16).zip(out.chunks_mut(16)) {
        let c = u32::from_be_bytes(ctr[12..16].try_into().unwrap()).wrapping_add(1);
        ctr[12..16].copy_from_slice(&c.to_be_bytes());
        let ks = aes.encrypt_block(&ctr);
        for i in 0..chunk_in.len() {
            chunk_out[i] = chunk_in[i] ^ ks[i];
        }
    }
    out
}

pub fn aes_gcm_seal(key: &[u8], nonce: &[u8; 12], plaintext: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    let aes = AesKey::new(key)?;
    let h = u128::from_be_bytes(aes.encrypt_block(&[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(nonce);
    j0[15] = 1;
    let ct = aes_gcm_ctr(&aes, &j0, plaintext);
    let s = ghash(h, aad, &ct);
    let tag = (s ^ u128::from_be_bytes(aes.encrypt_block(&j0))).to_be_bytes();
    let mut combined = Vec::with_capacity(12 + ct.len() + 16);
    combined.extend_from_slice(nonce);
    combined.extend_from_slice(&ct);
    combined.extend_from_slice(&tag);
    Some(combined)
}

pub fn aes_gcm_open(key: &[u8], combined: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if combined.len() < 28 {
        return None;
    }
    let aes = AesKey::new(key)?;
    let nonce = &combined[..12];
    let ct = &combined[12..combined.len() - 16];
    let tag = &combined[combined.len() - 16..];
    let h = u128::from_be_bytes(aes.encrypt_block(&[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(nonce);
    j0[15] = 1;
    let expected = (ghash(h, aad, ct) ^ u128::from_be_bytes(aes.encrypt_block(&j0))).to_be_bytes();
    if !ct_eq(tag, &expected) {
        return None;
    }
    Some(aes_gcm_ctr(&aes, &j0, ct))
}

fn install_aead(vm: &mut VM) {
    for &name in &["aes-gcm-keygen", "chacha20-keygen"] {
        vm.register_native(
            name,
            NativeArity::Exact(0),
            ControlPrimitiveKind::None,
            None,
            move |vm, _| {
                let mut key = vec![0u8; 32];
                fill_os_random(&mut key).map_err(|e| vm.runtime_error(format!("{name}: {e}")))?;
                vm.alloc_with_gc(|h| h.make_bytevector(key.clone()))
            },
        );
    }

    vm.register_native(
        "aes-gcm-encrypt",
        NativeArity::Range(2, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = extract_bytes(args[0], vm, "aes-gcm-encrypt")?;
            if !matches!(key.len(), 16 | 24 | 32) {
                return Err(vm.runtime_error(format!(
                    "aes-gcm-encrypt: key must be 16/24/32 bytes (got {})",
                    key.len()
                )));
            }
            let pt = extract_bytes(args[1], vm, "aes-gcm-encrypt")?;
            let aad = if args.len() == 3 {
                extract_bytes(args[2], vm, "aes-gcm-encrypt")?
            } else {
                Vec::new()
            };
            let mut nonce = [0u8; 12];
            fill_os_random(&mut nonce)
                .map_err(|e| vm.runtime_error(format!("aes-gcm-encrypt: {e}")))?;
            let combined = aes_gcm_seal(&key, &nonce, &pt, &aad)
                .ok_or_else(|| vm.runtime_error("aes-gcm-encrypt: sealing failed"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(combined.clone()))
        },
    );

    vm.register_native(
        "aes-gcm-decrypt",
        NativeArity::Range(2, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key = extract_bytes(args[0], vm, "aes-gcm-decrypt")?;
            if !matches!(key.len(), 16 | 24 | 32) {
                return Err(vm.runtime_error(format!(
                    "aes-gcm-decrypt: key must be 16/24/32 bytes (got {})",
                    key.len()
                )));
            }
            let combined = extract_bytes(args[1], vm, "aes-gcm-decrypt")?;
            let aad = if args.len() == 3 {
                extract_bytes(args[2], vm, "aes-gcm-decrypt")?
            } else {
                Vec::new()
            };
            let pt = aes_gcm_open(&key, &combined, &aad).ok_or_else(|| {
                vm.runtime_error("aes-gcm-decrypt: authentication or decryption failed")
            })?;
            vm.alloc_with_gc(|h| h.make_bytevector(pt.clone()))
        },
    );

    vm.register_native(
        "chacha20-encrypt",
        NativeArity::Range(2, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key_vec = extract_bytes(args[0], vm, "chacha20-encrypt")?;
            let key: [u8; 32] = key_vec.try_into().map_err(|v: Vec<u8>| {
                vm.runtime_error(format!(
                    "chacha20-encrypt: key must be 32 bytes (got {})",
                    v.len()
                ))
            })?;
            let pt = extract_bytes(args[1], vm, "chacha20-encrypt")?;
            let aad = if args.len() == 3 {
                extract_bytes(args[2], vm, "chacha20-encrypt")?
            } else {
                Vec::new()
            };
            let mut nonce = [0u8; 12];
            fill_os_random(&mut nonce)
                .map_err(|e| vm.runtime_error(format!("chacha20-encrypt: {e}")))?;
            let combined = chacha20_poly1305_seal(&key, &nonce, &pt, &aad);
            vm.alloc_with_gc(|h| h.make_bytevector(combined.clone()))
        },
    );

    vm.register_native(
        "chacha20-decrypt",
        NativeArity::Range(2, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key_vec = extract_bytes(args[0], vm, "chacha20-decrypt")?;
            let key: [u8; 32] = key_vec.try_into().map_err(|v: Vec<u8>| {
                vm.runtime_error(format!(
                    "chacha20-decrypt: key must be 32 bytes (got {})",
                    v.len()
                ))
            })?;
            let combined = extract_bytes(args[1], vm, "chacha20-decrypt")?;
            let aad = if args.len() == 3 {
                extract_bytes(args[2], vm, "chacha20-decrypt")?
            } else {
                Vec::new()
            };
            let pt = chacha20_poly1305_open(&key, &combined, &aad).ok_or_else(|| {
                vm.runtime_error("chacha20-decrypt: authentication or decryption failed")
            })?;
            vm.alloc_with_gc(|h| h.make_bytevector(pt.clone()))
        },
    );
}

// ============================================================================
// Ed25519 Digital Signatures (RFC 8032)
// ============================================================================

struct Ed25519Curve {
    p: BigInt,
    l: BigInt,
    d: BigInt,
    i_sqrt: BigInt,
    base: ExtPoint,
}

#[derive(Clone)]
struct ExtPoint {
    x: BigInt,
    y: BigInt,
    z: BigInt,
    t: BigInt,
}

fn mod_pos(a: &BigInt, m: &BigInt) -> BigInt {
    let r = a % m;
    if r.is_negative() { &r + m } else { r }
}

fn mod_pow(base: &BigInt, exp: &BigInt, m: &BigInt) -> BigInt {
    let mut res = BigInt::one();
    let mut b = mod_pos(base, m);
    let bits = exp.bit_length();
    let two = BigInt::from_i64(2);
    let mut e = exp.clone();
    for _ in 0..bits {
        if e.is_odd() {
            res = &(&res * &b) % m;
        }
        b = &(&b * &b) % m;
        e = &e / &two;
    }
    res
}

fn bigint_from_le_bytes(bytes: &[u8]) -> BigInt {
    let mut be = bytes.to_vec();
    be.reverse();
    let hex = bytes_to_hex(&be);
    BigInt::from_str_radix(&hex, 16).unwrap_or_else(BigInt::zero)
}

fn bigint_to_le_bytes_32(n: &BigInt) -> [u8; 32] {
    let hex = n.to_string_radix(16);
    let padded = if hex.len() % 2 == 1 {
        format!("0{hex}")
    } else {
        hex
    };
    let be = hex_to_bytes(&padded).unwrap_or_default();
    let mut out = [0u8; 32];
    for (i, &b) in be.iter().rev().take(32).enumerate() {
        out[i] = b;
    }
    out
}

impl Ed25519Curve {
    fn new() -> Self {
        let p = &BigInt::one().shl_bits(255) - &BigInt::from_i64(19);
        let l = &BigInt::one().shl_bits(252)
            + &BigInt::from_str_radix("27742317777372353535851937790883648493", 10).unwrap();
        let p_minus_2 = &p - &BigInt::from_i64(2);
        let d = mod_pos(
            &(&BigInt::from_i64(-121665) * &mod_pow(&BigInt::from_i64(121666), &p_minus_2, &p)),
            &p,
        );
        let i_sqrt = mod_pow(
            &BigInt::from_i64(2),
            &(&(&p - &BigInt::one()) / &BigInt::from_i64(4)),
            &p,
        );
        let by = mod_pos(
            &(&BigInt::from_i64(4) * &mod_pow(&BigInt::from_i64(5), &p_minus_2, &p)),
            &p,
        );
        let bx = BigInt::from_str_radix(
            "15112221349535400772501151409588531511454012693041857206046113283949847762202",
            10,
        )
        .unwrap();
        let bt = &(&bx * &by) % &p;
        let base = ExtPoint {
            x: bx,
            y: by,
            z: BigInt::one(),
            t: bt,
        };
        Self {
            p,
            l,
            d,
            i_sqrt,
            base,
        }
    }

    fn identity() -> ExtPoint {
        ExtPoint {
            x: BigInt::zero(),
            y: BigInt::one(),
            z: BigInt::one(),
            t: BigInt::zero(),
        }
    }

    fn add(&self, a: &ExtPoint, b: &ExtPoint) -> ExtPoint {
        let p = &self.p;
        let a_ = mod_pos(&(&(&a.y - &a.x) * &(&b.y - &b.x)), p);
        let b_ = mod_pos(&(&(&a.y + &a.x) * &(&b.y + &b.x)), p);
        let c_ = mod_pos(&(&(&(&BigInt::from_i64(2) * &a.t) * &b.t) * &self.d), p);
        let d_ = mod_pos(&(&(&BigInt::from_i64(2) * &a.z) * &b.z), p);
        let e = mod_pos(&(&b_ - &a_), p);
        let f = mod_pos(&(&d_ - &c_), p);
        let g = mod_pos(&(&d_ + &c_), p);
        let h = mod_pos(&(&b_ + &a_), p);
        ExtPoint {
            x: mod_pos(&(&e * &f), p),
            y: mod_pos(&(&g * &h), p),
            z: mod_pos(&(&f * &g), p),
            t: mod_pos(&(&e * &h), p),
        }
    }

    fn scalar_mul(&self, point: &ExtPoint, scalar: &BigInt) -> ExtPoint {
        let mut q = Self::identity();
        let mut p_cur = point.clone();
        let bits = scalar.bit_length();
        let two = BigInt::from_i64(2);
        let mut s = scalar.clone();
        for _ in 0..bits {
            if s.is_odd() {
                q = self.add(&q, &p_cur);
            }
            p_cur = self.add(&p_cur, &p_cur);
            s = &s / &two;
        }
        q
    }

    fn encode_point(&self, pt: &ExtPoint) -> [u8; 32] {
        let p_minus_2 = &self.p - &BigInt::from_i64(2);
        let zinv = mod_pow(&pt.z, &p_minus_2, &self.p);
        let x = mod_pos(&(&pt.x * &zinv), &self.p);
        let y = mod_pos(&(&pt.y * &zinv), &self.p);
        let mut out = bigint_to_le_bytes_32(&y);
        if x.is_odd() {
            out[31] |= 0x80;
        }
        out
    }

    fn decode_point(&self, bytes: &[u8; 32]) -> Option<ExtPoint> {
        let mut y_bytes = *bytes;
        let sign = (y_bytes[31] >> 7) != 0;
        y_bytes[31] &= 0x7F;
        let y = bigint_from_le_bytes(&y_bytes);
        if y >= self.p {
            return None;
        }
        let y2 = mod_pos(&(&y * &y), &self.p);
        let u = mod_pos(&(&y2 - &BigInt::one()), &self.p);
        let v = mod_pos(&(&(&self.d * &y2) + &BigInt::one()), &self.p);
        let v3 = mod_pos(&(&(&v * &v) * &v), &self.p);
        let v7 = mod_pos(&(&(&v3 * &v3) * &v), &self.p);
        let uv3 = mod_pos(&(&u * &v3), &self.p);
        let uv7 = mod_pos(&(&u * &v7), &self.p);
        let exp = &(&self.p - &BigInt::from_i64(5)) / &BigInt::from_i64(8);
        let mut x = mod_pos(&(&uv3 * &mod_pow(&uv7, &exp, &self.p)), &self.p);

        let vx2 = mod_pos(&(&v * &(&x * &x)), &self.p);
        if vx2 != u {
            let neg_u = mod_pos(&(-&u), &self.p);
            if vx2 != neg_u {
                return None;
            }
            x = mod_pos(&(&x * &self.i_sqrt), &self.p);
        }
        if x.is_zero() && sign {
            return None;
        }
        if x.is_odd() != sign {
            x = mod_pos(&(-&x), &self.p);
        }
        let t = mod_pos(&(&x * &y), &self.p);
        Some(ExtPoint {
            x,
            y,
            z: BigInt::one(),
            t,
        })
    }

    fn public_key(&self, seed: &[u8; 32]) -> [u8; 32] {
        let mut h = sha512(seed);
        h[0] &= 248;
        h[31] &= 63;
        h[31] |= 64;
        let s = bigint_from_le_bytes(&h[..32]);
        let pt = self.scalar_mul(&self.base, &s);
        self.encode_point(&pt)
    }

    fn sign(&self, seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
        let mut h = sha512(seed);
        h[0] &= 248;
        h[31] &= 63;
        h[31] |= 64;
        let s = bigint_from_le_bytes(&h[..32]);
        let prefix = &h[32..64];
        let pub_bytes = self.encode_point(&self.scalar_mul(&self.base, &s));

        let mut r_in = Vec::with_capacity(32 + msg.len());
        r_in.extend_from_slice(prefix);
        r_in.extend_from_slice(msg);
        let r = mod_pos(&bigint_from_le_bytes(&sha512(&r_in)), &self.l);
        let r_enc = self.encode_point(&self.scalar_mul(&self.base, &r));

        let mut k_in = Vec::with_capacity(64 + msg.len());
        k_in.extend_from_slice(&r_enc);
        k_in.extend_from_slice(&pub_bytes);
        k_in.extend_from_slice(msg);
        let k = mod_pos(&bigint_from_le_bytes(&sha512(&k_in)), &self.l);
        let s_sig = mod_pos(&(&r + &(&k * &s)), &self.l);
        let s_enc = bigint_to_le_bytes_32(&s_sig);

        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&r_enc);
        sig[32..].copy_from_slice(&s_enc);
        sig
    }

    fn verify(&self, pub_bytes: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
        let Some(a_pt) = self.decode_point(pub_bytes) else {
            return false;
        };
        let r_bytes: [u8; 32] = sig[..32].try_into().unwrap();
        let Some(r_pt) = self.decode_point(&r_bytes) else {
            return false;
        };
        let s = bigint_from_le_bytes(&sig[32..64]);
        if s >= self.l {
            return false;
        }
        let mut k_in = Vec::with_capacity(64 + msg.len());
        k_in.extend_from_slice(&r_bytes);
        k_in.extend_from_slice(pub_bytes);
        k_in.extend_from_slice(msg);
        let k = mod_pos(&bigint_from_le_bytes(&sha512(&k_in)), &self.l);

        let lhs = self.scalar_mul(&self.base, &s);
        let rhs = self.add(&r_pt, &self.scalar_mul(&a_pt, &k));
        self.encode_point(&lhs) == self.encode_point(&rhs)
    }
}

pub fn ed25519_public_key(seed: &[u8; 32]) -> [u8; 32] {
    Ed25519Curve::new().public_key(seed)
}

pub fn ed25519_sign(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    Ed25519Curve::new().sign(seed, msg)
}

pub fn ed25519_verify(pub_bytes: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
    Ed25519Curve::new().verify(pub_bytes, msg, sig)
}

fn install_ed25519(vm: &mut VM) {
    vm.register_native(
        "ed25519-keygen",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            let mut seed = [0u8; 32];
            fill_os_random(&mut seed)
                .map_err(|e| vm.runtime_error(format!("ed25519-keygen: {e}")))?;
            let curve = Ed25519Curve::new();
            let pub_key = curve.public_key(&seed);

            vm.heap.disable_gc();
            let res = (|| {
                let priv_val = vm.heap.make_bytevector(seed.to_vec())?;
                let pub_val = vm.heap.make_bytevector(pub_key.to_vec())?;
                let k_priv = vm.interner.symbol_value("private");
                let k_pub = vm.interner.symbol_value("public");
                let mut entries = HashMap::new();
                entries.insert(vm.heap.hash_key(k_priv), (k_priv, priv_val));
                entries.insert(vm.heap.hash_key(k_pub), (k_pub, pub_val));
                vm.heap
                    .allocate(HeapObject::HashMap(Box::new(HashMapObject { entries })))
            })();
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "ed25519-sign",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let key_vec = extract_bytes(args[0], vm, "ed25519-sign")?;
            let seed: [u8; 32] = key_vec.try_into().map_err(|v: Vec<u8>| {
                vm.runtime_error(format!(
                    "ed25519-sign: private key must be 32 bytes (got {})",
                    v.len()
                ))
            })?;
            let msg = extract_bytes(args[1], vm, "ed25519-sign")?;
            let curve = Ed25519Curve::new();
            let sig = curve.sign(&seed, &msg).to_vec();
            vm.alloc_with_gc(|h| h.make_bytevector(sig.clone()))
        },
    );

    vm.register_native(
        "ed25519-verify",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pub_vec = extract_bytes(args[0], vm, "ed25519-verify")?;
            let msg = extract_bytes(args[1], vm, "ed25519-verify")?;
            let sig_vec = extract_bytes(args[2], vm, "ed25519-verify")?;
            let Ok(pub_bytes): Result<[u8; 32], _> = pub_vec.try_into() else {
                return Ok(Value::FALSE);
            };
            let Ok(sig_bytes): Result<[u8; 64], _> = sig_vec.try_into() else {
                return Ok(Value::FALSE);
            };
            let curve = Ed25519Curve::new();
            Ok(Value::from_bool(curve.verify(&pub_bytes, &msg, &sig_bytes)))
        },
    );
}
