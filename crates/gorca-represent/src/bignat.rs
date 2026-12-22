// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal exact arbitrary-precision natural number used only by the A2 rational oracle
//! (ADR-0036 §3.5). Base 2^64 limbs, little-endian, no trailing zero limbs.
//!
//! The A2 oracle sums `r_m u_m k_m / R(v)` over presentable nodes exactly; using a common
//! denominator per distinct `R(v)` keeps every comparison exact with no floating point and no
//! external bignum dependency.

#![allow(
    clippy::cast_possible_truncation,
    reason = "limbs are split/combined base 2^64 words with explicit masks and shifts"
)]

use std::cmp::Ordering;

/// Arbitrary-precision non-negative integer (normalised: no trailing zero limbs).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct BigNat {
    limbs: Vec<u64>,
}

impl BigNat {
    pub(crate) fn from_u64(value: u64) -> Self {
        if value == 0 {
            Self { limbs: Vec::new() }
        } else {
            Self { limbs: vec![value] }
        }
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    #[cfg(test)]
    fn normalise(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn limb(&self, index: usize) -> u64 {
        self.limbs.get(index).copied().unwrap_or(0)
    }

    /// Multiply by a `u64`.
    pub(crate) fn mul_small(&self, factor: u64) -> Self {
        if factor == 0 || self.is_zero() {
            return Self::default();
        }
        let mut out = Vec::with_capacity(self.limbs.len() + 1);
        let mut carry = 0u128;
        for &limb in &self.limbs {
            let cur = u128::from(limb) * u128::from(factor) + carry;
            out.push(cur as u64);
            carry = cur >> 64;
        }
        if carry != 0 {
            out.push(carry as u64);
        }
        Self { limbs: out }
    }

    /// In-place addition.
    pub(crate) fn add_assign(&mut self, other: &BigNat) {
        let len = self.limbs.len().max(other.limbs.len());
        if self.limbs.len() < len {
            self.limbs.resize(len, 0);
        }
        let mut carry = 0u128;
        for i in 0..len {
            let cur = u128::from(self.limbs[i]) + u128::from(other.limb(i)) + carry;
            self.limbs[i] = cur as u64;
            carry = cur >> 64;
        }
        if carry != 0 {
            self.limbs.push(carry as u64);
        }
    }

    /// Schoolbook multiplication.
    #[cfg(test)]
    pub(crate) fn mul(&self, other: &BigNat) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::default();
        }
        let mut out = vec![0u64; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &b) in other.limbs.iter().enumerate() {
                let idx = i + j;
                let cur = u128::from(out[idx]) + u128::from(a) * u128::from(b) + carry;
                out[idx] = cur as u64;
                carry = cur >> 64;
            }
            out[i + other.limbs.len()] = carry as u64;
        }
        let mut result = Self { limbs: out };
        result.normalise();
        result
    }

    /// Floor of `self / den`; returns `u64::MAX` if the quotient does not fit (callers stay far
    /// below it). `den` must be non-zero; a zero denominator returns 0.
    pub(crate) fn div_floor_u64(&self, den: &BigNat) -> u64 {
        if den.is_zero() || self.is_zero() {
            return 0;
        }
        if self < den {
            return 0;
        }
        let mut lo = 0u64;
        let mut hi = u64::MAX;
        while lo < hi {
            let delta = hi - lo;
            let mid = lo + delta / 2 + delta % 2;
            if den.mul_small(mid) <= *self {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }

    /// Round-half-up of `self / den`: `floor((2N + D) / (2D))` for non-negative integers.
    pub(crate) fn round_half_up_div_u64(&self, den: &BigNat) -> u64 {
        if den.is_zero() {
            return 0;
        }
        let mut doubled = self.mul_small(2);
        doubled.add_assign(den);
        let doubled_den = den.mul_small(2);
        doubled.div_floor_u64(&doubled_den)
    }
}

impl Ord for BigNat {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.limbs.len().cmp(&other.limbs.len()) {
            Ordering::Equal => self.limbs.iter().rev().cmp(other.limbs.iter().rev()),
            order => order,
        }
    }
}

impl PartialOrd for BigNat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
