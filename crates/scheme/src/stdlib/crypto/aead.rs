//! Pure-Rust ChaCha20-Poly1305 and AES-GCM authenticated encryption.

use super::*;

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

pub(super) fn install_aead(vm: &mut VM) {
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
