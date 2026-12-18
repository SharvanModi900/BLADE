//! Exact decimal arithmetic — the only fractional type in the runtime.
//!
//! [`Decimal`] is an `i128` mantissa with an explicit scale, carrying the author's digits rather than
//! an approximation of them. Business facts demand this: committed state is replayed from a journal
//! and compared against a snapshot (`0.1 + 0.2 != 0.3` is a corruption there, not a curiosity),
//! uniqueness constraints are decided on value equality, and a bytecode VM may evaluate an expression
//! once while an interpreter evaluates it twice.
//!
//! Equality and ordering rescale to the larger scale, so `1.0` and `1.00` are the same fact, while
//! display keeps the authored scale so a currency sum never silently loses a digit.
//!
//! Arithmetic is checked rather than total: `add`, `sub`, `mul`, `div` and `rescale` answer `None`
//! where the result would exceed [`MAX_DECIMAL_SCALE`] or the mantissa range. A `None` becomes a
//! diagnostic in the pass that produced it, never a wrapped number in stored state. Division answers
//! `None` unless a [`Rounding`] mode is supplied by name, because the mode is a business decision.

use std::cmp::Ordering;
use std::fmt;

/// Maximum fractional digits a [`Decimal`] may carry. 18 keeps cross-multiplication of two
/// fractional parts inside `i128`, so ordering is total and infallible.
pub const MAX_DECIMAL_SCALE: u8 = 18;
/// Exact decimal number: `mantissa / 10^scale`.
///
/// Equality and ordering rescale to the larger scale, so `1.0` and `1.00` are the same
/// fact; storage normalises trailing zeros so hashing is consistent with equality.
#[derive(Clone, Copy, Debug, Default)]
pub struct Decimal {
    mantissa: i128,
    scale: u8,
}

/// Arithmetic here is checked rather than total: `add`, `sub` and `mul` answer `None` where the
/// corresponding `std::ops` traits would panic or wrap. Implementing those traits would advertise
/// semantics this type deliberately refuses, so the naming overlap is allowed and explained.
#[allow(clippy::should_implement_trait)]
impl Decimal {
    pub fn new(mantissa: i128, scale: u8) -> Self {
        Decimal {
            mantissa,
            scale: scale.min(MAX_DECIMAL_SCALE),
        }
    }

    pub fn from_i64(value: i64) -> Self {
        Decimal {
            mantissa: value as i128,
            scale: 0,
        }
    }

    pub fn zero(scale: u8) -> Self {
        Decimal::new(0, scale)
    }

    pub fn mantissa(self) -> i128 {
        self.mantissa
    }

    pub fn scale(self) -> u8 {
        self.scale
    }

    pub fn is_zero(self) -> bool {
        self.mantissa == 0
    }

    pub fn signum(self) -> i8 {
        self.mantissa.signum() as i8
    }

    /// Parse an exact decimal literal. Accepts an optional sign, digits, and at most one
    /// dot; rejects exponents, since `1e-3` cannot be given an unambiguous declared scale.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (sign, rest) = match text.as_bytes()[0] {
            b'-' => (-1i128, &text[1..]),
            b'+' => (1i128, &text[1..]),
            _ => (1i128, text),
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        let mut parts = rest.split('.');
        let integer = parts.next().unwrap_or("");
        let fraction = parts.next();
        if parts.next().is_some() {
            return None;
        }
        if integer.is_empty() && fraction.is_none_or(|f| f.is_empty()) {
            return None;
        }
        let scale = fraction.map_or(0, |f| f.len()) as u8;
        if scale > MAX_DECIMAL_SCALE {
            return None;
        }
        let digits = format!("{integer}{}", fraction.unwrap_or(""));
        let mantissa: i128 = digits.parse().ok()?;
        Some(Decimal {
            mantissa: mantissa * sign,
            scale,
        })
    }

    /// Strip trailing zeros. Gives the unique representative used for hashing.
    pub fn normalized(self) -> Self {
        let mut d = self;
        while d.scale > 0 && d.mantissa % 10 == 0 {
            d.mantissa /= 10;
            d.scale -= 1;
        }
        d
    }

    fn powers(scale: u8) -> i128 {
        let mut p: i128 = 1;
        for _ in 0..scale {
            p *= 10;
        }
        p
    }

    /// Total ordering, computed without ever rescaling the mantissa into overflow.
    pub fn compare(self, other: Self) -> Ordering {
        let a = self.normalized();
        let b = other.normalized();
        let sa = a.signum();
        let sb = b.signum();
        if sa != sb {
            return sa.cmp(&sb);
        }
        let unit_a = Self::powers(a.scale);
        let unit_b = Self::powers(b.scale);
        let int_a = a.mantissa.div_euclid(unit_a);
        let int_b = b.mantissa.div_euclid(unit_b);
        match int_a.cmp(&int_b) {
            Ordering::Equal => {}
            ord => return ord,
        }
        let frac_a = a.mantissa.rem_euclid(unit_a);
        let frac_b = b.mantissa.rem_euclid(unit_b);
        // frac_x < 10^scale_x, so each product is bounded by 10^(sa+sb) <= 10^36.
        (frac_a * unit_b).cmp(&(frac_b * unit_a))
    }

    pub fn add(self, other: Self) -> Option<Self> {
        let scale = self.scale.max(other.scale);
        let a = self
            .mantissa
            .checked_mul(Self::powers(scale - self.scale))?;
        let b = other
            .mantissa
            .checked_mul(Self::powers(scale - other.scale))?;
        Some(Decimal {
            mantissa: a.checked_add(b)?,
            scale,
        })
    }

    pub fn sub(self, other: Self) -> Option<Self> {
        self.add(Decimal {
            mantissa: other.mantissa.checked_neg()?,
            scale: other.scale,
        })
    }

    pub fn neg(self) -> Option<Self> {
        Some(Decimal {
            mantissa: self.mantissa.checked_neg()?,
            scale: self.scale,
        })
    }

    /// Multiplication widens scale, so an undeclared scale is a definition error rather
    /// than something to guess at: `price * qty` at scale 2 gives scale 4.
    pub fn mul(self, other: Self) -> Option<Self> {
        let scale = self.scale.checked_add(other.scale)?;
        if scale > MAX_DECIMAL_SCALE {
            return None;
        }
        Some(Decimal {
            mantissa: self.mantissa.checked_mul(other.mantissa)?,
            scale,
        })
    }

    /// Rounding policy for division. Division is total only once the policy is declared, so
    /// the surface format requires it; there is no default.
    pub fn div(self, other: Self, scale: u8, mode: Rounding) -> Option<Self> {
        if other.is_zero() || scale > MAX_DECIMAL_SCALE {
            return None;
        }
        // value = (self.mantissa * 10^other.scale) / (other.mantissa * 10^self.scale)
        let num = self.mantissa.checked_mul(Self::powers(other.scale))?;
        let den = other.mantissa.checked_mul(Self::powers(self.scale))?;
        let scaled = num.checked_mul(Self::powers(scale))?;
        // Truncating division, so |raw| never exceeds the true magnitude: a bump only ever
        // moves away from zero, and the sign decides which way that is.
        let raw = scaled.checked_div(den)?;
        let rem = scaled.checked_rem(den)?;
        let negative = (scaled < 0) != (den < 0);
        let twice = rem.checked_mul(2)?.abs();
        let magnitude = den.abs();
        let bump = match mode {
            Rounding::Down => false,
            Rounding::HalfUp => twice >= magnitude,
            Rounding::HalfEven => twice > magnitude || (twice == magnitude && raw % 2 != 0),
        };
        let mantissa = if bump {
            if negative {
                raw.checked_sub(1)?
            } else {
                raw.checked_add(1)?
            }
        } else {
            raw
        };
        Some(Decimal { mantissa, scale })
    }

    /// Re-express at a larger scale. Reducing scale is refused unless exact, so no write
    /// silently discards digits the author declared.
    pub fn rescale(self, scale: u8) -> Option<Self> {
        if scale >= self.scale {
            let factor = Self::powers(scale - self.scale);
            return Some(Decimal {
                mantissa: self.mantissa.checked_mul(factor)?,
                scale,
            });
        }
        let factor = Self::powers(self.scale - scale);
        if self.mantissa % factor != 0 {
            return None;
        }
        Some(Decimal {
            mantissa: self.mantissa / factor,
            scale,
        })
    }
}

/// How division resolves a remainder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rounding {
    /// Truncate toward zero.
    Down,
    /// Away from zero on a tie.
    HalfUp,
    /// To the even neighbour on a tie.
    HalfEven,
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.compare(*other) == Ordering::Equal
    }
}

impl Eq for Decimal {}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        // `Decimal` is `Ord` with no unrepresentable pair, so the two must agree by construction
        // rather than by two readings of `compare`.
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(*other)
    }
}

impl std::hash::Hash for Decimal {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let n = self.normalized();
        n.mantissa.hash(state);
        n.scale.hash(state);
    }
}

impl fmt::Display for Decimal {
    /// Renders the exact digits the author wrote: scale is part of the value, so `0.30` never
    /// prints as `0.3`. The sign comes from the whole value and is printed once.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let negative = self.mantissa < 0;
        // Splitting on magnitude avoids the trap `div_euclid` sets for negatives: flooring
        // -0.50 would put the borrow in the integer part and print -1.50.
        let magnitude = self.mantissa.unsigned_abs();
        let unit = Self::powers(self.scale) as u128;
        let int = magnitude / unit;
        let sign = if negative { "-" } else { "" };
        if self.scale == 0 {
            return write!(f, "{sign}{int}");
        }
        let frac = magnitude % unit;
        write!(
            f,
            "{sign}{int}.{frac:0>width$}",
            width = self.scale as usize
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decimal_keeps_the_authored_digits() {
        let d = Decimal::parse("12.34").unwrap();
        assert_eq!(d.to_string(), "12.34");
        assert_eq!(Decimal::parse("0.005").unwrap().to_string(), "0.005");
        assert_eq!(Decimal::parse("-0.50").unwrap().to_string(), "-0.50");
        assert_eq!(Decimal::parse("100").unwrap().to_string(), "100");
        assert_eq!(Decimal::parse("1.2.3"), None);
        assert_eq!(Decimal::parse("1e3"), None);
        assert_eq!(Decimal::parse(""), None);
    }

    #[test]
    fn float_style_literals_never_appear() {
        // 0.1 + 0.2 is exactly 0.3 because the arithmetic is on integers.
        let sum = Decimal::parse("0.1")
            .unwrap()
            .add(Decimal::parse("0.2").unwrap())
            .unwrap();
        assert_eq!(sum, Decimal::parse("0.3").unwrap());
        assert_eq!(sum.to_string(), "0.3");
        // The result keeps the authored scale, so a currency sum never silently loses a digit.
        let cents = Decimal::parse("0.10")
            .unwrap()
            .add(Decimal::parse("0.20").unwrap())
            .unwrap();
        assert_eq!(cents.to_string(), "0.30");
        assert_eq!(cents.scale(), 2);
    }

    #[test]
    fn ordering_survives_different_scales() {
        let values = [
            Decimal::parse("1.5").unwrap(),
            Decimal::parse("-10.005").unwrap(),
            Decimal::parse("0.50").unwrap(),
            Decimal::parse("1.49999").unwrap(),
            Decimal::parse("0.5").unwrap(),
        ];
        let mut sorted = values.to_vec();
        sorted.sort();
        let printed: Vec<String> = sorted.iter().map(|d| d.to_string()).collect();
        // `0.50` and `0.5` are the same number, so their relative order is the input's: a sort is
        // stable, and the dump must not depend on which of two equal spellings came first.
        assert_eq!(printed, ["-10.005", "0.50", "0.5", "1.49999", "1.5"]);
        assert_eq!(
            Decimal::parse("0.5").unwrap(),
            Decimal::parse("0.500").unwrap()
        );
    }

    #[test]
    fn equality_and_hash_agree_across_scales() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let a = Decimal::parse("2.500").unwrap();
        let b = Decimal::parse("2.5").unwrap();
        assert_eq!(a, b);
        let hash = |d: &Decimal| {
            let mut h = DefaultHasher::new();
            d.hash(&mut h);
            h.finish()
        };
        assert_eq!(hash(&a), hash(&b));
    }

    #[test]
    fn multiplication_widens_scale_and_rescale_refuses_loss() {
        let a = Decimal::parse("1.25").unwrap();
        let b = Decimal::parse("3.4").unwrap();
        assert_eq!(a.mul(b).unwrap().to_string(), "4.250");
        assert_eq!(Decimal::parse("1.25").unwrap().rescale(1), None);
        assert_eq!(
            Decimal::parse("1.250")
                .unwrap()
                .rescale(2)
                .unwrap()
                .to_string(),
            "1.25"
        );
    }

    #[test]
    fn division_needs_an_explicit_policy() {
        let a = Decimal::parse("10").unwrap();
        let b = Decimal::parse("4").unwrap();
        assert_eq!(a.div(b, 2, Rounding::Down).unwrap().to_string(), "2.50");
        let c = Decimal::parse("1").unwrap();
        assert_eq!(
            c.div(Decimal::from_i64(3), 4, Rounding::HalfUp)
                .unwrap()
                .to_string(),
            "0.3333"
        );
        // A tie is exactly where the modes disagree, which is why there is no default.
        let tie = Decimal::parse("0.125").unwrap();
        let one = Decimal::from_i64(1);
        assert_eq!(
            tie.div(one, 2, Rounding::HalfUp).unwrap().to_string(),
            "0.13"
        );
        assert_eq!(
            tie.div(one, 2, Rounding::HalfEven).unwrap().to_string(),
            "0.12"
        );
        assert_eq!(
            Decimal::parse("-0.125")
                .unwrap()
                .div(one, 2, Rounding::HalfUp)
                .unwrap()
                .to_string(),
            "-0.13"
        );
        assert_eq!(a.div(Decimal::zero(0), 2, Rounding::Down), None);
        assert_eq!(a.div(b, MAX_DECIMAL_SCALE + 1, Rounding::Down), None);
    }
}
