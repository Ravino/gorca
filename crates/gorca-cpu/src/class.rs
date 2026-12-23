// SPDX-License-Identifier: GPL-3.0-or-later
//! Numeric classes of kernels (ADR-0038 section 2.1).
//!
//! Every registry entry declares one class. `Exact` and `ExactOrder` kernels may be used
//! anywhere; `Bounded` kernels are only for advisory layers (SOM, model inference/training) or
//! inside an exact-preserving screening wrapper whose final result is recomputed with the
//! canonical scalar specification (NC-1). The canonical specification of every float kernel is
//! the portable safe-Rust function in `gorca-cpu` (NC-2).

use std::fmt;

/// How a kernel's output relates to the portable specification.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum KernelClass {
    /// Bit-identical to the portable function for every input (text and integer kernels, and
    /// the deterministic scalar elementary functions).
    Exact,
    /// The output order/selection is bit-identical to the portable order over the same input
    /// scores (the scores themselves may come from a bounded kernel). Used by `f32-topk`.
    ExactOrder,
    /// Floating-point output differs from an f64 oracle within a declared bound (ADR-0038
    /// section 2.1, NC-1): either at most `max_ulp` units in the last place of the rounded
    /// oracle value, or at most `max_abs` in absolute terms. Never used for a reproducible
    /// decision (ADR-0027 CD-4).
    Bounded { max_ulp: u16, max_abs: f32 },
}

impl KernelClass {
    /// `Exact` or `ExactOrder`: results may be used for reproducible decisions.
    #[must_use]
    pub const fn is_exact_family(self) -> bool {
        matches!(self, Self::Exact | Self::ExactOrder)
    }

    /// Whether the class is `Bounded`.
    #[must_use]
    pub const fn is_bounded(self) -> bool {
        matches!(self, Self::Bounded { .. })
    }

    /// The declared `(max_ulp, max_abs)` for a bounded kernel.
    #[must_use]
    pub const fn bound(self) -> Option<(u16, f32)> {
        match self {
            Self::Bounded { max_ulp, max_abs } => Some((max_ulp, max_abs)),
            Self::Exact | Self::ExactOrder => None,
        }
    }

    /// Conservative absolute error bound for a `Bounded` kernel whose output magnitude is at
    /// most `magnitude` (the larger of the declared absolute and ULP terms). `None` for
    /// `Exact`/`ExactOrder` kernels, which have no error.
    #[must_use]
    pub fn abs_error_bound(self, magnitude: f32) -> Option<f64> {
        match self {
            Self::Bounded { max_ulp, max_abs } => {
                let magnitude = if magnitude.is_finite() {
                    magnitude.abs()
                } else {
                    f32::INFINITY
                };
                let ulp = f64::from(f32_ulp(magnitude));
                Some(f64::from(max_abs).max(f64::from(max_ulp) * ulp))
            }
            Self::Exact | Self::ExactOrder => None,
        }
    }

    /// Does `got` satisfy the declared bound against `oracle` (computed in f64)?
    ///
    /// For `Exact`/`ExactOrder` this checks the rounded f64 oracle; equivalence to the portable
    /// function is checked by the kernel's differential tests, not here. Non-finite values must
    /// match exactly by kind (`NaN` with `NaN`, `±inf` with the same sign).
    /// Exact compares bit-for-bit with the canonical f64 -> f32 rounding of the oracle.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::float_cmp)]
    pub fn within_bound(self, oracle: f64, got: f32) -> bool {
        if oracle.is_nan() || got.is_nan() {
            return oracle.is_nan() && got.is_nan();
        }
        if oracle.is_infinite() || got.is_infinite() {
            return got == oracle as f32;
        }
        let err = (f64::from(got) - oracle).abs();
        match self {
            Self::Exact | Self::ExactOrder => got == oracle as f32,
            Self::Bounded { max_ulp, max_abs } => {
                if err <= f64::from(max_abs) {
                    return true;
                }
                let rounded = oracle as f32;
                let ulp = f64::from(f32_ulp(rounded));
                err <= f64::from(max_ulp) * ulp
            }
        }
    }
}

/// One unit in the last place of a finite f32 (the distance to the next larger magnitude).
#[must_use]
fn f32_ulp(x: f32) -> f32 {
    let a = x.abs();
    if a == 0.0 {
        return f32::from_bits(1);
    }
    let bits = a.to_bits();
    if bits >= 0x7f80_0000 {
        return a;
    }
    f32::from_bits(bits + 1) - a
}

impl fmt::Display for KernelClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact => f.write_str("exact"),
            Self::ExactOrder => f.write_str("exact-order"),
            Self::Bounded { max_ulp, max_abs } => {
                write!(f, "bounded(ulp<={max_ulp}, abs<={max_abs:e})")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_accepts_within_and_rejects_outside() {
        let b = KernelClass::Bounded {
            max_ulp: 4,
            max_abs: 1e-6,
        };
        assert!(b.within_bound(1.0, 1.0));
        assert!(b.within_bound(0.0, 5e-7));
        assert!(!b.within_bound(0.0, 2e-6));
        // One ulp of 1.0 is 2^-23 ~ 1.19e-7; 4 ulp = 4.77e-7.
        assert!(b.within_bound(1.0, 1.0 + 4.0 * f32::EPSILON));
        assert!(!b.within_bound(1.0, 1.0 + 16.0 * f32::EPSILON));
        assert!(b.within_bound(f64::NAN, f32::NAN));
        assert!(!b.within_bound(f64::NAN, 1.0));
        assert!(b.within_bound(f64::INFINITY, f32::INFINITY));
        assert!(!b.within_bound(f64::INFINITY, f32::NEG_INFINITY));
    }

    #[test]
    fn absolute_bound_derives_from_declared_class() {
        let b = KernelClass::Bounded {
            max_ulp: 32,
            max_abs: 1e-4,
        };
        let bound = b.abs_error_bound(1.0).expect("bounded class");
        assert!((bound - 1e-4).abs() < 1e-11, "{bound}");
        assert_eq!(b.abs_error_bound(0.0), Some(bound));
        assert_eq!(KernelClass::Exact.abs_error_bound(1.0), None);
        let huge = KernelClass::Bounded {
            max_ulp: 64,
            max_abs: 1e-3,
        };
        assert!(huge.abs_error_bound(1e30).is_some_and(|bound| bound > 1e20));
    }

    #[test]
    fn formatting_and_helpers() {
        assert!(KernelClass::Exact.is_exact_family());
        assert!(KernelClass::ExactOrder.is_exact_family());
        assert!(!KernelClass::Exact.is_bounded());
        assert_eq!(KernelClass::Exact.to_string(), "exact");
        assert_eq!(KernelClass::ExactOrder.to_string(), "exact-order");
        assert!(
            KernelClass::Bounded {
                max_ulp: 2,
                max_abs: 1e-5
            }
            .to_string()
            .starts_with("bounded(ulp<=2, abs<=")
        );
    }
}
