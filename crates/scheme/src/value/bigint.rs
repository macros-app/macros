use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Rem, Sub};

/// Arbitrary-precision signed integer using base-2^32 little-endian limbs.
/// Zero external dependencies; supports Knuth Algorithm D division, GCD/LCM,
/// `exact_integer_sqrt`, power, bit shifts, and IEEE-754 exact fraction extraction.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    pub is_negative: bool,
    /// Little-endian base-2^32 limbs with no trailing zeros. Zero is represented by empty limbs and `is_negative = false`.
    limbs: Vec<u32>,
}

impl BigInt {
    /// Upper bound on exact integer bit-length produced by VM/stdlib numeric operations
    /// (65,536 bits ≈ 19,728 decimal digits). Prevents unbounded memory growth and O(n^2)
    /// schoolbook multiplication/GCD hangs on adversarial exponents or repeated squaring.
    pub const MAX_EXACT_BITS: usize = 65_536;

    pub fn zero() -> Self {
        Self {
            is_negative: false,
            limbs: Vec::new(),
        }
    }

    pub fn one() -> Self {
        Self {
            is_negative: false,
            limbs: vec![1],
        }
    }

    pub fn from_i64(v: i64) -> Self {
        if v == 0 {
            return Self::zero();
        }
        let is_negative = v < 0;
        let mag = v.unsigned_abs();
        Self::from_u64_signed(mag, is_negative)
    }

    pub fn from_u64(v: u64) -> Self {
        Self::from_u64_signed(v, false)
    }

    pub fn from_u128(v: u128) -> Self {
        if v == 0 {
            return Self::zero();
        }
        let mut limbs = Vec::with_capacity(4);
        let mut x = v;
        while x != 0 {
            limbs.push(x as u32);
            x >>= 32;
        }
        Self {
            is_negative: false,
            limbs,
        }
    }

    fn from_u64_signed(mag: u64, is_negative: bool) -> Self {
        if mag == 0 {
            return Self::zero();
        }
        let lo = mag as u32;
        let hi = (mag >> 32) as u32;
        let limbs = if hi == 0 { vec![lo] } else { vec![lo, hi] };
        Self { is_negative, limbs }
    }

    fn normalized(mut is_negative: bool, mut limbs: Vec<u32>) -> Self {
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        if limbs.is_empty() {
            is_negative = false;
        }
        Self { is_negative, limbs }
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    pub fn is_one(&self) -> bool {
        !self.is_negative && self.limbs.as_slice() == [1]
    }

    pub fn is_neg_one(&self) -> bool {
        self.is_negative && self.limbs.as_slice() == [1]
    }

    pub fn magnitude_le_one(&self) -> bool {
        self.limbs.is_empty() || self.limbs.as_slice() == [1]
    }

    pub fn is_negative(&self) -> bool {
        self.is_negative && !self.limbs.is_empty()
    }

    pub fn is_even(&self) -> bool {
        self.limbs.first().is_none_or(|&w| (w & 1) == 0)
    }

    pub fn is_odd(&self) -> bool {
        !self.is_even()
    }

    pub fn magnitude(&self) -> Self {
        Self {
            is_negative: false,
            limbs: self.limbs.clone(),
        }
    }

    pub fn limb_count(&self) -> usize {
        self.limbs.len()
    }

    pub fn to_i64(&self) -> Option<i64> {
        if self.limbs.is_empty() {
            return Some(0);
        }
        if self.limbs.len() > 2 {
            return None;
        }
        let lo = self.limbs[0] as u64;
        let hi = if self.limbs.len() == 2 {
            self.limbs[1] as u64
        } else {
            0
        };
        let mag = lo | (hi << 32);
        if self.is_negative {
            if mag == (i64::MAX as u64) + 1 {
                Some(i64::MIN)
            } else if mag <= i64::MAX as u64 {
                Some(-(mag as i64))
            } else {
                None
            }
        } else if mag <= i64::MAX as u64 {
            Some(mag as i64)
        } else {
            None
        }
    }

    pub fn to_f64(&self) -> f64 {
        if self.limbs.is_empty() {
            return 0.0;
        }
        let mut acc = 0.0f64;
        for &limb in self.limbs.iter().rev() {
            acc = acc * 4_294_967_296.0 + (limb as f64);
        }
        if self.is_negative { -acc } else { acc }
    }

    pub fn from_str_radix(s: &str, radix: u32) -> Option<Self> {
        if !(2..=36).contains(&radix) {
            return None;
        }
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            return None;
        }
        let mut idx = 0;
        let mut negative = false;
        match bytes[0] {
            b'-' => {
                negative = true;
                idx = 1;
            }
            b'+' => {
                idx = 1;
            }
            _ => {}
        }
        if idx >= bytes.len() {
            return None;
        }

        let mut limbs: Vec<u32> = Vec::new();
        let rad = radix as u64;
        for &b in &bytes[idx..] {
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'z' => (b - b'a') as u32 + 10,
                b'A'..=b'Z' => (b - b'A') as u32 + 10,
                _ => return None,
            };
            if digit >= radix {
                return None;
            }
            let mut carry = digit as u64;
            for limb in &mut limbs {
                let prod = (*limb as u64) * rad + carry;
                *limb = prod as u32;
                carry = prod >> 32;
            }
            if carry != 0 {
                limbs.push(carry as u32);
            }
        }
        Some(Self::normalized(negative, limbs))
    }

    pub fn to_string_radix(&self, radix: u32) -> String {
        assert!((2..=36).contains(&radix));
        if self.is_zero() {
            return "0".to_string();
        }
        const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let mut work = self.limbs.clone();
        let rad = radix as u64;
        let mut chars: Vec<u8> = Vec::new();
        while !work.is_empty() {
            let mut rem: u64 = 0;
            for limb in work.iter_mut().rev() {
                let cur = (rem << 32) | (*limb as u64);
                *limb = (cur / rad) as u32;
                rem = cur % rad;
            }
            while work.last() == Some(&0) {
                work.pop();
            }
            chars.push(DIGITS[rem as usize]);
        }
        if self.is_negative {
            chars.push(b'-');
        }
        chars.reverse();
        String::from_utf8(chars).unwrap_or_default()
    }

    pub fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
        if a.len() != b.len() {
            return a.len().cmp(&b.len());
        }
        for i in (0..a.len()).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        Ordering::Equal
    }

    fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        let n = a.len().max(b.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry: u64 = 0;
        for i in 0..n {
            let av = a.get(i).copied().unwrap_or(0) as u64;
            let bv = b.get(i).copied().unwrap_or(0) as u64;
            let sum = av + bv + carry;
            out.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        out
    }

    /// Assumes `a >= b`.
    fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow: i64 = 0;
        for (i, &limb) in a.iter().enumerate() {
            let av = limb as i64;
            let bv = b.get(i).copied().unwrap_or(0) as i64;
            let diff = av - bv - borrow;
            if diff < 0 {
                out.push((diff + (1i64 << 32)) as u32);
                borrow = 1;
            } else {
                out.push(diff as u32);
                borrow = 0;
            }
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }

    fn mul_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        if a.is_empty() || b.is_empty() {
            return Vec::new();
        }
        let mut out = vec![0u32; a.len() + b.len()];
        for i in 0..a.len() {
            let ai = a[i] as u64;
            let mut carry: u64 = 0;
            for j in 0..b.len() {
                let prod = ai * (b[j] as u64) + (out[i + j] as u64) + carry;
                out[i + j] = prod as u32;
                carry = prod >> 32;
            }
            out[i + b.len()] = carry as u32;
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }

    fn div_rem_small(a: &[u32], d: u32) -> (Vec<u32>, u32) {
        let d64 = d as u64;
        let mut q = vec![0u32; a.len()];
        let mut rem: u64 = 0;
        for i in (0..a.len()).rev() {
            let cur = (rem << 32) | (a[i] as u64);
            q[i] = (cur / d64) as u32;
            rem = cur % d64;
        }
        while q.last() == Some(&0) {
            q.pop();
        }
        (q, rem as u32)
    }

    /// Knuth Algorithm D for unsigned base-2^32 division.
    fn div_rem_mag(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
        assert!(!v.is_empty(), "BigInt division by zero");
        match Self::cmp_mag(u, v) {
            Ordering::Less => return (Vec::new(), u.to_vec()),
            Ordering::Equal => return (vec![1], Vec::new()),
            Ordering::Greater => {}
        }
        if v.len() == 1 {
            let (q, r) = Self::div_rem_small(u, v[0]);
            return (q, if r == 0 { Vec::new() } else { vec![r] });
        }

        let n = v.len();
        let m = u.len() - n;
        let shift = v[n - 1].leading_zeros();

        // Normalize divisor and dividend so top bit of vn[n-1] is 1.
        let mut vn = vec![0u32; n];
        if shift > 0 {
            for i in (1..n).rev() {
                vn[i] = (v[i] << shift) | (v[i - 1] >> (32 - shift));
            }
            vn[0] = v[0] << shift;
        } else {
            vn.copy_from_slice(v);
        }

        let mut un = vec![0u32; u.len() + 1];
        if shift > 0 {
            un[u.len()] = u[u.len() - 1] >> (32 - shift);
            for i in (1..u.len()).rev() {
                un[i] = (u[i] << shift) | (u[i - 1] >> (32 - shift));
            }
            un[0] = u[0] << shift;
        } else {
            un[..u.len()].copy_from_slice(u);
        }

        let mut q = vec![0u32; m + 1];
        let b: u128 = 1u128 << 32;
        let vn1 = vn[n - 1] as u128;
        let vn2 = vn[n - 2] as u128;

        for j in (0..=m).rev() {
            let num = ((un[j + n] as u128) << 32) | (un[j + n - 1] as u128);
            let mut qhat = num / vn1;
            let mut rhat = num % vn1;

            while qhat >= b || qhat * vn2 > (rhat << 32) + (un[j + n - 2] as u128) {
                qhat -= 1;
                rhat += vn1;
                if rhat >= b {
                    break;
                }
            }

            // Multiply and subtract qhat * vn from un[j..=j+n]
            let mut borrow: i128 = 0;
            for i in 0..n {
                let p = qhat * (vn[i] as u128);
                let t = (un[j + i] as i128) - borrow - ((p & 0xFFFF_FFFF) as i128);
                un[j + i] = t as u32;
                borrow = ((p >> 32) as i128) - (t >> 32);
            }
            let t = (un[j + n] as i128) - borrow;
            un[j + n] = t as u32;

            q[j] = qhat as u32;
            if t < 0 {
                // qhat was 1 too large: add back vn
                q[j] = q[j].wrapping_sub(1);
                let mut carry: u64 = 0;
                for i in 0..n {
                    let s = (un[j + i] as u64) + (vn[i] as u64) + carry;
                    un[j + i] = s as u32;
                    carry = s >> 32;
                }
                un[j + n] = un[j + n].wrapping_add(carry as u32);
            }
        }

        // Unnormalize remainder
        let mut r = vec![0u32; n];
        if shift > 0 {
            for i in 0..(n - 1) {
                r[i] = (un[i] >> shift) | (un[i + 1] << (32 - shift));
            }
            r[n - 1] = un[n - 1] >> shift;
        } else {
            r.copy_from_slice(&un[..n]);
        }

        while q.last() == Some(&0) {
            q.pop();
        }
        while r.last() == Some(&0) {
            r.pop();
        }
        (q, r)
    }

    pub fn quotient_and_remainder(&self, divisor: &Self) -> (Self, Self) {
        assert!(!divisor.is_zero(), "BigInt division by zero");
        let (q_limbs, r_limbs) = Self::div_rem_mag(&self.limbs, &divisor.limbs);
        let q_neg = self.is_negative != divisor.is_negative;
        let r_neg = self.is_negative;
        (
            Self::normalized(q_neg, q_limbs),
            Self::normalized(r_neg, r_limbs),
        )
    }

    pub fn shl_bits(&self, bits: usize) -> Self {
        if self.is_zero() || bits == 0 {
            return self.clone();
        }
        let word_shift = bits / 32;
        let bit_shift = bits % 32;
        let mut out = vec![0u32; word_shift + self.limbs.len() + 1];
        if bit_shift == 0 {
            out[word_shift..word_shift + self.limbs.len()].copy_from_slice(&self.limbs);
        } else {
            let mut carry = 0u32;
            for (i, &w) in self.limbs.iter().enumerate() {
                out[word_shift + i] = (w << bit_shift) | carry;
                carry = w >> (32 - bit_shift);
            }
            out[word_shift + self.limbs.len()] = carry;
        }
        Self::normalized(self.is_negative, out)
    }

    pub fn shr_bits(&self, bits: usize) -> Self {
        if self.is_zero() || bits == 0 {
            return self.clone();
        }
        let word_shift = bits / 32;
        if word_shift >= self.limbs.len() {
            return Self::zero();
        }
        let bit_shift = bits % 32;
        let len = self.limbs.len() - word_shift;
        let mut out = vec![0u32; len];
        if bit_shift == 0 {
            out.copy_from_slice(&self.limbs[word_shift..]);
        } else {
            for i in 0..len {
                let lo = self.limbs[word_shift + i] >> bit_shift;
                let hi = if word_shift + i + 1 < self.limbs.len() {
                    self.limbs[word_shift + i + 1] << (32 - bit_shift)
                } else {
                    0
                };
                out[i] = lo | hi;
            }
        }
        Self::normalized(self.is_negative, out)
    }

    pub fn bit_length(&self) -> usize {
        if self.limbs.is_empty() {
            return 0;
        }
        let top = *self.limbs.last().unwrap();
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    pub fn power(&self, mut exp: usize) -> Self {
        if exp == 0 {
            return Self::one();
        }
        let mut result = Self::one();
        let mut base = self.clone();
        while exp > 0 {
            if (exp & 1) == 1 {
                result = &result * &base;
            }
            exp >>= 1;
            if exp > 0 {
                base = &base * &base;
            }
        }
        result
    }

    pub fn gcd(a: &Self, b: &Self) -> Self {
        let mut x = a.magnitude();
        let mut y = b.magnitude();
        while !y.is_zero() {
            let r = &x % &y;
            x = y;
            y = r;
        }
        x
    }

    pub fn lcm(a: &Self, b: &Self) -> Self {
        if a.is_zero() || b.is_zero() {
            return Self::zero();
        }
        let g = Self::gcd(a, b);
        (&a.magnitude() / &g) * b.magnitude()
    }

    /// Returns `(root, remainder)` such that `root^2 + remainder = self` and `root^2 <= self < (root+1)^2`.
    pub fn exact_integer_sqrt(&self) -> (Self, Self) {
        assert!(
            !self.is_negative,
            "exact_integer_sqrt requires non-negative input"
        );
        if self.is_zero() {
            return (Self::zero(), Self::zero());
        }
        let bits = self.bit_length();
        let mut x = Self::one().shl_bits(bits.div_ceil(2));
        loop {
            let next = (&x + &(self / &x)).shr_bits(1);
            if next >= x {
                let rem = self - &(&x * &x);
                return (x, rem);
            }
            x = next;
        }
    }

    /// Converts a finite IEEE-754 `f64` into its exact dyadic rational `(numerator, denominator)`.
    pub fn exact_fraction(d: f64) -> Option<(Self, Self)> {
        if !d.is_finite() {
            return None;
        }
        if d == 0.0 {
            return Some((Self::zero(), Self::one()));
        }
        let bits = d.to_bits();
        let negative = (bits >> 63) != 0;
        let exp_bits = ((bits >> 52) & 0x7FF) as i32;
        let frac_bits = bits & 0x000F_FFFF_FFFF_FFFF;

        let (mantissa, exp) = if exp_bits == 0 {
            (frac_bits, -1022 - 52)
        } else {
            (frac_bits | (1u64 << 52), exp_bits - 1023 - 52)
        };

        let mut num = Self::from_u64_signed(mantissa, negative);
        let mut den = Self::one();
        if exp >= 0 {
            num = num.shl_bits(exp as usize);
        } else {
            den = den.shl_bits((-exp) as usize);
        }
        Some((num, den))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.is_negative != other.is_negative {
            return if self.is_negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let mag = Self::cmp_mag(&self.limbs, &other.limbs);
        if self.is_negative { mag.reverse() } else { mag }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Neg for &BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        if self.is_zero() {
            BigInt::zero()
        } else {
            BigInt {
                is_negative: !self.is_negative,
                limbs: self.limbs.clone(),
            }
        }
    }
}

impl Neg for BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        -&self
    }
}

impl Add for &BigInt {
    type Output = BigInt;
    fn add(self, rhs: &BigInt) -> BigInt {
        if self.is_negative == rhs.is_negative {
            BigInt::normalized(self.is_negative, BigInt::add_mag(&self.limbs, &rhs.limbs))
        } else {
            match BigInt::cmp_mag(&self.limbs, &rhs.limbs) {
                Ordering::Equal => BigInt::zero(),
                Ordering::Greater => {
                    BigInt::normalized(self.is_negative, BigInt::sub_mag(&self.limbs, &rhs.limbs))
                }
                Ordering::Less => {
                    BigInt::normalized(rhs.is_negative, BigInt::sub_mag(&rhs.limbs, &self.limbs))
                }
            }
        }
    }
}

impl Add for BigInt {
    type Output = BigInt;
    fn add(self, rhs: BigInt) -> BigInt {
        &self + &rhs
    }
}

impl Sub for &BigInt {
    type Output = BigInt;
    fn sub(self, rhs: &BigInt) -> BigInt {
        self + &(-rhs)
    }
}

impl Sub for BigInt {
    type Output = BigInt;
    fn sub(self, rhs: BigInt) -> BigInt {
        &self - &rhs
    }
}

impl Mul for &BigInt {
    type Output = BigInt;
    fn mul(self, rhs: &BigInt) -> BigInt {
        if self.is_zero() || rhs.is_zero() {
            return BigInt::zero();
        }
        BigInt::normalized(
            self.is_negative != rhs.is_negative,
            BigInt::mul_mag(&self.limbs, &rhs.limbs),
        )
    }
}

impl Mul for BigInt {
    type Output = BigInt;
    fn mul(self, rhs: BigInt) -> BigInt {
        &self * &rhs
    }
}

impl Div for &BigInt {
    type Output = BigInt;
    fn div(self, rhs: &BigInt) -> BigInt {
        self.quotient_and_remainder(rhs).0
    }
}

impl Div for BigInt {
    type Output = BigInt;
    fn div(self, rhs: BigInt) -> BigInt {
        &self / &rhs
    }
}

impl Rem for &BigInt {
    type Output = BigInt;
    fn rem(self, rhs: &BigInt) -> BigInt {
        self.quotient_and_remainder(rhs).1
    }
}

impl Rem for BigInt {
    type Output = BigInt;
    fn rem(self, rhs: BigInt) -> BigInt {
        &self % &rhs
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_radix(10))
    }
}

impl fmt::Debug for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BigInt({})", self)
    }
}
