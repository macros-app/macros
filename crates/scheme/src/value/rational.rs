use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Sub};

use super::bigint::BigInt;

/// Canonical reduced exact rational `numerator / denominator` with `denominator > 0`
/// and `gcd(|numerator|, denominator) == 1`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Rational {
    pub numerator: BigInt,
    pub denominator: BigInt,
}

impl Rational {
    pub fn new(mut numerator: BigInt, mut denominator: BigInt) -> Self {
        assert!(
            !denominator.is_zero(),
            "Rational denominator cannot be zero"
        );
        if numerator.is_zero() {
            return Self {
                numerator: BigInt::zero(),
                denominator: BigInt::one(),
            };
        }
        if denominator.is_negative() {
            numerator = -numerator;
            denominator = -denominator;
        }
        let g = BigInt::gcd(&numerator, &denominator);
        if g > BigInt::one() {
            numerator = &numerator / &g;
            denominator = &denominator / &g;
        }
        Self {
            numerator,
            denominator,
        }
    }

    /// Constructs a canonical `Rational` from an already-coprime `(numerator, denominator)` pair
    /// (`gcd(|numerator|, |denominator|) == 1`), normalizing zero and sign without running `gcd`.
    pub fn from_reduced(mut numerator: BigInt, mut denominator: BigInt) -> Self {
        assert!(
            !denominator.is_zero(),
            "Rational denominator cannot be zero"
        );
        if numerator.is_zero() {
            return Self {
                numerator: BigInt::zero(),
                denominator: BigInt::one(),
            };
        }
        if denominator.is_negative() {
            numerator = -numerator;
            denominator = -denominator;
        }
        Self {
            numerator,
            denominator,
        }
    }

    pub fn from_bigint(n: BigInt) -> Self {
        Self {
            numerator: n,
            denominator: BigInt::one(),
        }
    }

    pub fn from_i64(n: i64) -> Self {
        Self::from_bigint(BigInt::from_i64(n))
    }

    pub fn is_integer(&self) -> bool {
        self.denominator == BigInt::one()
    }

    pub fn is_zero(&self) -> bool {
        self.numerator.is_zero()
    }

    pub fn magnitude(&self) -> Self {
        Self {
            numerator: self.numerator.magnitude(),
            denominator: self.denominator.clone(),
        }
    }

    pub fn to_f64(&self) -> f64 {
        let num_f = self.numerator.to_f64();
        let den_f = self.denominator.to_f64();
        if num_f.is_finite() && den_f.is_finite() && den_f != 0.0 {
            return num_f / den_f;
        }
        // Scale down when both numerator and denominator exceed f64::MAX
        let shift = self
            .numerator
            .bit_length()
            .max(self.denominator.bit_length())
            .saturating_sub(1000);
        if shift > 0 {
            self.numerator.shr_bits(shift).to_f64() / self.denominator.shr_bits(shift).to_f64()
        } else {
            num_f / den_f
        }
    }

    pub fn floor_int(&self) -> BigInt {
        let (q, r) = self.numerator.quotient_and_remainder(&self.denominator);
        if !r.is_zero() && self.numerator.is_negative() {
            &q - &BigInt::one()
        } else {
            q
        }
    }

    pub fn ceiling_int(&self) -> BigInt {
        let (q, r) = self.numerator.quotient_and_remainder(&self.denominator);
        if !r.is_zero() && !self.numerator.is_negative() {
            &q + &BigInt::one()
        } else {
            q
        }
    }

    pub fn truncate_int(&self) -> BigInt {
        &self.numerator / &self.denominator
    }

    /// R7RS banker's rounding (round half to even).
    pub fn round_int(&self) -> BigInt {
        let (q, r) = self.numerator.quotient_and_remainder(&self.denominator);
        if r.is_zero() {
            return q;
        }
        let two_r = &r.magnitude() * &BigInt::from_i64(2);
        match two_r.cmp(&self.denominator) {
            Ordering::Less => q,
            Ordering::Greater => {
                if self.numerator.is_negative() {
                    &q - &BigInt::one()
                } else {
                    &q + &BigInt::one()
                }
            }
            Ordering::Equal => {
                if q.is_even() {
                    q
                } else if self.numerator.is_negative() {
                    &q - &BigInt::one()
                } else {
                    &q + &BigInt::one()
                }
            }
        }
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        (&self.numerator * &other.denominator).cmp(&(&other.numerator * &self.denominator))
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Neg for &Rational {
    type Output = Rational;
    fn neg(self) -> Rational {
        Rational {
            numerator: -&self.numerator,
            denominator: self.denominator.clone(),
        }
    }
}

impl Add for &Rational {
    type Output = Rational;
    fn add(self, rhs: &Rational) -> Rational {
        let n = &(&self.numerator * &rhs.denominator) + &(&rhs.numerator * &self.denominator);
        let d = &self.denominator * &rhs.denominator;
        Rational::new(n, d)
    }
}

impl Sub for &Rational {
    type Output = Rational;
    fn sub(self, rhs: &Rational) -> Rational {
        let n = &(&self.numerator * &rhs.denominator) - &(&rhs.numerator * &self.denominator);
        let d = &self.denominator * &rhs.denominator;
        Rational::new(n, d)
    }
}

impl Mul for &Rational {
    type Output = Rational;
    fn mul(self, rhs: &Rational) -> Rational {
        Rational::new(
            &self.numerator * &rhs.numerator,
            &self.denominator * &rhs.denominator,
        )
    }
}

impl Div for &Rational {
    type Output = Rational;
    fn div(self, rhs: &Rational) -> Rational {
        assert!(!rhs.is_zero(), "Rational division by zero");
        Rational::new(
            &self.numerator * &rhs.denominator,
            &self.denominator * &rhs.numerator,
        )
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_integer() {
            write!(f, "{}", self.numerator)
        } else {
            write!(f, "{}/{}", self.numerator, self.denominator)
        }
    }
}

impl fmt::Debug for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Rational({})", self)
    }
}
