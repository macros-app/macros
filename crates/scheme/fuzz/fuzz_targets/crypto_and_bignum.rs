#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use macros_scheme::stdlib::crypto::{
    aes_gcm_open, aes_gcm_seal, base64_decode, base64_encode, chacha20_poly1305_open,
    chacha20_poly1305_seal, ed25519_public_key, ed25519_sign, ed25519_verify, hex_decode,
    hex_encode, hmac_sha256, sha256, sha384, sha512,
};
use macros_scheme::{BigInt, Rational};

#[derive(Arbitrary, Debug)]
struct BigIntSpec {
    negative: bool,
    limbs: Vec<u32>,
}

impl BigIntSpec {
    fn to_bigint(&self, max_limbs: usize) -> BigInt {
        let mut n = BigInt::zero();
        for &w in self.limbs.iter().take(max_limbs) {
            n = &n.shl_bits(32) + &BigInt::from_u64(u64::from(w));
        }
        if self.negative { -n } else { n }
    }
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    selector: u8,
    a: BigIntSpec,
    b: BigIntSpec,
    c: BigIntSpec,
    shift: u8,
    radix: u8,
    radix_str: String,
    float_bits: u64,
    key32: [u8; 32],
    nonce12: [u8; 12],
    plaintext: Vec<u8>,
    aad: Vec<u8>,
    untrusted: Vec<u8>,
    tamper_idx: u16,
    tamper_mask: u8,
    ed_pub: [u8; 32],
    ed_sig: [u8; 64],
}

fuzz_target!(|input: FuzzInput| {
    // 1. Multi-limb BigInt invariants (addition, subtraction, multiplication,
    //    Knuth Algorithm D division, shifts, GCD/LCM, exact integer sqrt, radix).
    let a = input.a.to_bigint(8);
    let b = input.b.to_bigint(6);
    let c = input.c.to_bigint(4);

    assert_eq!(&a + &b, &b + &a);
    assert_eq!(&(&a + &b) - &b, a);
    assert_eq!(&a * &b, &b * &a);
    assert_eq!(&(&a + &b) * &c, &(&a * &c) + &(&b * &c));

    let shift = usize::from(input.shift % 160);
    assert_eq!(a.shl_bits(shift).shr_bits(shift), a);

    if !b.is_zero() {
        let (q, r) = a.quotient_and_remainder(&b);
        assert_eq!(&(&q * &b) + &r, a, "div/rem identity violated");
        assert!(
            r.magnitude() < b.magnitude(),
            "remainder magnitude >= divisor magnitude"
        );
        if !r.is_zero() {
            assert_eq!(
                r.is_negative(),
                a.is_negative(),
                "remainder sign must match dividend"
            );
        }
        assert_eq!(&a / &b, q);
        assert_eq!(&a % &b, r);
    }

    let g = BigInt::gcd(&a, &b);
    if !g.is_zero() {
        assert!((&a % &g).is_zero());
        assert!((&b % &g).is_zero());
    }
    if !a.is_zero() && !b.is_zero() {
        let l = BigInt::lcm(&a, &b);
        assert_eq!(&g * &l, &a.magnitude() * &b.magnitude());
    }

    let mag_a = a.magnitude();
    let (root, rem) = mag_a.exact_integer_sqrt();
    assert!(!rem.is_negative());
    assert_eq!(&(&root * &root) + &rem, mag_a);
    let next = &root + &BigInt::one();
    assert!(&next * &next > mag_a);

    let radix = 2 + u32::from(input.radix % 35);
    let rendered = a.to_string_radix(radix);
    let reparsed = BigInt::from_str_radix(&rendered, radix)
        .expect("BigInt::to_string_radix output must reparse");
    assert_eq!(reparsed, a);
    let radix_sample: String = input.radix_str.chars().take(128).collect();
    let _ = BigInt::from_str_radix(&radix_sample, radix);

    let f = f64::from_bits(input.float_bits);
    if let Some((num, den)) = BigInt::exact_fraction(f) {
        assert!(!den.is_zero() && !den.is_negative());
        let rat = Rational::new(num, den);
        if f.is_normal() && rat.denominator.bit_length() < 1020 {
            assert_eq!(rat.to_f64(), f);
        }
    }

    // 2. Exact Rational invariants.
    if !b.is_zero() && !c.is_zero() {
        let r1 = Rational::new(a.clone(), b.clone());
        let r2 = Rational::new(c.clone(), b.clone());
        assert!(!r1.denominator.is_zero() && !r1.denominator.is_negative());
        assert_eq!(BigInt::gcd(&r1.numerator, &r1.denominator), BigInt::one());

        assert_eq!(&r1 + &r2, &r2 + &r1);
        assert_eq!(&(&r1 + &r2) - &r2, r1);
        assert_eq!(&(&r1 * &r2) / &r2, r1);

        let fl = r1.floor_int();
        let cl = r1.ceiling_int();
        let tr = r1.truncate_int();
        let rd = r1.round_int();
        assert!(fl <= tr && tr <= cl);
        assert!(fl <= rd && rd <= cl);
        assert!(&cl - &fl <= BigInt::one());
    }

    // 3. Encoding & hashing primitives.
    let pt = &input.plaintext[..input.plaintext.len().min(512)];
    let aad = &input.aad[..input.aad.len().min(256)];
    let untrusted = &input.untrusted[..input.untrusted.len().min(512)];

    let hex = hex_encode(pt);
    assert_eq!(hex_decode(&hex).as_deref(), Some(pt));
    if let Ok(s) = std::str::from_utf8(untrusted) {
        let _ = hex_decode(s);
        let _ = base64_decode(s);
    }
    for url_safe in [false, true] {
        for pad in [false, true] {
            let b64 = base64_encode(pt, url_safe, pad);
            assert_eq!(base64_decode(&b64).as_deref(), Some(pt));
        }
    }

    assert_eq!(sha256(pt), sha256(pt));
    assert_eq!(sha384(pt), sha384(pt));
    assert_eq!(sha512(pt), sha512(pt));
    assert_eq!(hmac_sha256(&input.key32, pt), hmac_sha256(&input.key32, pt));

    // 4. AES-GCM (128/192/256-bit keys) & ChaCha20-Poly1305 AEAD round-trip + tamper rejection.
    let mask = if input.tamper_mask == 0 {
        1
    } else {
        input.tamper_mask
    };

    for key_len in [16usize, 24, 32] {
        let key = &input.key32[..key_len];
        let sealed = aes_gcm_seal(key, &input.nonce12, pt, aad).expect("valid AES key must seal");
        let opened =
            aes_gcm_open(key, &sealed, aad).expect("valid AES-GCM ciphertext must decrypt");
        assert_eq!(opened.as_slice(), pt);

        let mut tampered = sealed;
        let idx = (input.tamper_idx as usize) % tampered.len();
        tampered[idx] ^= mask;
        assert!(
            aes_gcm_open(key, &tampered, aad).is_none(),
            "AES-GCM accepted tampered ciphertext/nonce/tag"
        );

        let _ = aes_gcm_open(key, untrusted, aad);
    }

    let cc_sealed = chacha20_poly1305_seal(&input.key32, &input.nonce12, pt, aad);
    let cc_opened = chacha20_poly1305_open(&input.key32, &cc_sealed, aad)
        .expect("valid ChaCha20-Poly1305 ciphertext must decrypt");
    assert_eq!(cc_opened.as_slice(), pt);

    let mut cc_tampered = cc_sealed;
    let idx = (input.tamper_idx as usize) % cc_tampered.len();
    cc_tampered[idx] ^= mask;
    assert!(
        chacha20_poly1305_open(&input.key32, &cc_tampered, aad).is_none(),
        "ChaCha20-Poly1305 accepted tampered ciphertext/nonce/tag"
    );
    let _ = chacha20_poly1305_open(&input.key32, untrusted, aad);

    // 5. Ed25519 (pure-Rust BigInt curve): gate heavy scalar-mul ops so overall exec/s stays high.
    if input.selector & 0x0F == 0 {
        let msg = &pt[..pt.len().min(64)];
        let _ = ed25519_verify(&input.ed_pub, msg, &input.ed_sig);
    }
    if input.selector == 0x5A {
        let msg = &pt[..pt.len().min(64)];
        let pk = ed25519_public_key(&input.key32);
        let sig = ed25519_sign(&input.key32, msg);
        assert!(
            ed25519_verify(&pk, msg, &sig),
            "Ed25519 sign/verify round-trip failed"
        );
        let mut bad_sig = sig;
        bad_sig[(input.tamper_idx as usize) % 64] ^= mask;
        assert!(
            !ed25519_verify(&pk, msg, &bad_sig),
            "Ed25519 verified a mutated signature"
        );
    }
});
