use std::fmt;
use std::str::FromStr;

use crate::error::EngineError;

/// Decimal scaling factor: 10^8 (eight fractional digits).
pub const SCALE: i128 = 100_000_000;
pub const DECIMALS: usize = 8;

/// Signed fixed-point decimal stored as an `i128` scaled by `10^8`.
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct FixedDec(pub i128);

impl FixedDec {
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(SCALE);

    #[inline]
    pub const fn from_raw(raw: i128) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> i128 {
        self.0
    }

    #[inline]
    pub const fn from_i64(value: i64) -> Option<Self> {
        match (value as i128).checked_mul(SCALE) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    #[inline]
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    #[inline]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }

    #[inline]
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }

    #[inline]
    pub fn checked_neg(self) -> Option<Self> {
        self.0.checked_neg().map(Self)
    }

    #[inline]
    pub fn checked_abs(self) -> Option<Self> {
        self.0.checked_abs().map(Self)
    }

    /// Multiplies two fixed-point decimals, truncating toward zero to 10^-8 precision.
    pub fn checked_mul(self, rhs: Self) -> Option<Self> {
        mul_div_trunc(self.0, rhs.0, SCALE as u128).map(Self)
    }

    /// Divides two fixed-point decimals, truncating toward zero to 10^-8 precision.
    pub fn checked_div(self, rhs: Self) -> Option<Self> {
        if rhs.0 == 0 {
            return None;
        }
        let sign_neg = (self.0 < 0) ^ (rhs.0 < 0);
        let num = self.0.unsigned_abs();
        let den = rhs.0.unsigned_abs();
        let mag = mul_div_u128(num, SCALE as u128, den)?;
        signed_from_u128(mag, sign_neg).map(Self)
    }

    /// Computes `(self * qty) / den` without losing intermediate precision.
    pub fn checked_mul_div(self, qty: Self, den: Self) -> Option<Self> {
        if den.0 == 0 {
            return None;
        }
        // Raw product is scaled by 10^16; dividing by raw den (10^8) yields scale 10^8.
        let sign_neg = (self.0 < 0) ^ (qty.0 < 0) ^ (den.0 < 0);
        let mag = mul_div_u128(
            self.0.unsigned_abs(),
            qty.0.unsigned_abs(),
            den.0.unsigned_abs(),
        )?;
        signed_from_u128(mag, sign_neg).map(Self)
    }
}

/// Computes `(a * b) / denom` truncating toward zero with 256-bit intermediate precision.
pub fn mul_div_trunc(a: i128, b: i128, denom: u128) -> Option<i128> {
    if denom == 0 {
        return None;
    }
    let sign_neg = (a < 0) ^ (b < 0);
    let mag = mul_div_u128(a.unsigned_abs(), b.unsigned_abs(), denom)?;
    signed_from_u128(mag, sign_neg)
}

fn signed_from_u128(mag: u128, negative: bool) -> Option<i128> {
    if negative {
        let min_abs = 1u128 << 127;
        if mag > min_abs {
            None
        } else if mag == min_abs {
            Some(i128::MIN)
        } else {
            Some(-(mag as i128))
        }
    } else if mag > i128::MAX as u128 {
        None
    } else {
        Some(mag as i128)
    }
}

/// Exact `floor((a * b) / d)` on unsigned 128-bit integers using a 256-bit product.
fn mul_div_u128(a: u128, b: u128, d: u128) -> Option<u128> {
    if d == 0 {
        return None;
    }
    if let Some(prod) = a.checked_mul(b) {
        return Some(prod / d);
    }
    let (hi, lo) = mul_wide_u128(a, b);
    if hi >= d {
        return None;
    }
    // Restoring binary long division of (hi:lo) by d.
    let mut rem = hi;
    let mut quot = 0u128;
    for shift in (0..128).rev() {
        let bit = (lo >> shift) & 1;
        let overflow = rem >> 127;
        rem = (rem << 1) | bit;
        if overflow == 1 || rem >= d {
            rem = rem.wrapping_sub(d);
            quot |= 1u128 << shift;
        }
    }
    Some(quot)
}

fn mul_wide_u128(a: u128, b: u128) -> (u128, u128) {
    let a_lo = a as u64 as u128;
    let a_hi = a >> 64;
    let b_lo = b as u64 as u128;
    let b_hi = b >> 64;

    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;

    let mid = (p0 >> 64) + (p1 as u64 as u128) + (p2 as u64 as u128);
    let lo = (p0 & 0xFFFF_FFFF_FFFF_FFFF) | (mid << 64);
    let hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
    (hi, lo)
}

impl fmt::Debug for FixedDec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FixedDec({})", self)
    }
}

impl fmt::Display for FixedDec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let abs = self.0.unsigned_abs();
        let whole = abs / SCALE as u128;
        let frac = abs % SCALE as u128;
        if self.0 < 0 {
            f.write_str("-")?;
        }
        write!(f, "{whole}")?;
        if frac != 0 {
            let mut buf = format!("{frac:08}");
            while buf.ends_with('0') {
                buf.pop();
            }
            write!(f, ".{buf}")?;
        }
        Ok(())
    }
}

impl FromStr for FixedDec {
    type Err = EngineError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(EngineError::InvalidDecimal("empty string".to_string()));
        }
        let (negative, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        if rest.is_empty() {
            return Err(EngineError::InvalidDecimal(s.to_string()));
        }

        let (whole_s, frac_s) = match rest.split_once('.') {
            Some((w, f)) => {
                if w.is_empty() || f.is_empty() || f.contains('.') {
                    return Err(EngineError::InvalidDecimal(s.to_string()));
                }
                (w, Some(f))
            }
            None => (rest, None),
        };

        let mut mag: u128 = 0;
        for b in whole_s.bytes() {
            if !b.is_ascii_digit() {
                return Err(EngineError::InvalidDecimal(s.to_string()));
            }
            mag = mag
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u128))
                .ok_or_else(|| EngineError::InvalidDecimal(format!("overflow: {s}")))?;
        }
        mag = mag
            .checked_mul(SCALE as u128)
            .ok_or_else(|| EngineError::InvalidDecimal(format!("overflow: {s}")))?;

        if let Some(fs) = frac_s {
            if fs.len() > DECIMALS {
                return Err(EngineError::InvalidDecimal(format!(
                    "too many decimals: {s}"
                )));
            }
            let mut frac: u128 = 0;
            for b in fs.bytes() {
                if !b.is_ascii_digit() {
                    return Err(EngineError::InvalidDecimal(s.to_string()));
                }
                frac = frac * 10 + (b - b'0') as u128;
            }
            for _ in fs.len()..DECIMALS {
                frac *= 10;
            }
            mag = mag
                .checked_add(frac)
                .ok_or_else(|| EngineError::InvalidDecimal(format!("overflow: {s}")))?;
        }

        let val = signed_from_u128(mag, negative)
            .ok_or_else(|| EngineError::InvalidDecimal(format!("overflow: {s}")))?;
        Ok(Self(val))
    }
}
