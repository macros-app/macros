//! Pure-Rust Ed25519 key generation, signing, and verification.

use super::*;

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

pub(super) fn install_ed25519(vm: &mut VM) {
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
