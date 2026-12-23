// SPDX-License-Identifier: GPL-3.0-or-later
//! Vector kernels with their length thresholds applied (ADR-0038 section 2.3, CD-2): below
//! `min_len` the portable function runs inline with no indirect call, above it the resolved
//! implementation runs through the table.
//!
//! All float kernels are `Bounded` (see each kernel's class in [`crate::active`]): advisory
//! layers may use them directly; content ranking must recompute candidates with the canonical
//! scalar specification (`gorca_vector::dot` / `gorca_vector::cosine`) through the
//! exact-preserving screening wrapper (ADR-0038 NC-3, slice 0.8b2).

use crate::defs::{f32_axpy, f32_dot, f32_l2sq};
use crate::table::kernels;

/// Dot product of two `f32` slices (bounded; canonical specification: fixed left-to-right
/// accumulation, equal to `gorca_vector::dot`).
#[must_use]
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    if a.len().min(b.len()) < f32_dot::SPEC.min_len {
        f32_dot::dot_portable(a, b)
    } else {
        (kernels().f32_dot_fast)(a, b)
    }
}

/// Conservative absolute error bound between [`dot`] and the canonical fixed-order `f32` sum for
/// unit-domain inputs of length `dim`: the declared `f32-dot-fast` class bound plus the
/// worst-case rounding of the canonical left-to-right accumulation. Screening wrappers use it
/// as the `err_bound` of ADR-0038 NC-3; it is not a runtime dispatch choice.
#[must_use]
#[allow(clippy::cast_precision_loss)] // dim is bounded by the kernel domain (<= 4096)
pub fn dot_error_bound(dim: usize) -> f64 {
    let class = f32_dot::SPEC.class.abs_error_bound(1.0).unwrap_or(0.0);
    class + (dim as f64 + 2.0) * f64::from(f32::EPSILON)
}

/// `y += a * x` over the common prefix (bounded).
pub fn axpy(y: &mut [f32], a: f32, x: &[f32]) {
    if y.len().min(x.len()) < f32_axpy::SPEC.min_len {
        f32_axpy::axpy_portable(y, a, x);
    } else {
        (kernels().f32_axpy)(y, a, x);
    }
}

/// Squared L2 norm accumulated in `f64` (bounded).
#[must_use]
pub fn l2sq(v: &[f32]) -> f64 {
    if v.len() < f32_l2sq::SPEC.min_len {
        f32_l2sq::l2sq_portable(v)
    } else {
        (kernels().f32_l2sq)(v)
    }
}

/// Advisory cosine of two vectors: `dot(a, b) / sqrt(l2sq(a) * l2sq(b))` (bounded; zero
/// vector yields `0.0`). The canonical contract is `gorca_vector::cosine` (unit-normalised in
/// `f64`, fixed scalar dot); never use this result for a reproducible decision.
#[must_use]
#[allow(clippy::cast_possible_truncation)] // advisory score is stored as f32
pub fn cosine_fast(a: &[f32], b: &[f32]) -> f32 {
    let d = dot(a, b);
    let denom = (l2sq(a) * l2sq(b)).sqrt();
    if denom.is_nan() {
        f32::NAN
    } else if denom == 0.0 || denom.is_infinite() {
        0.0
    } else {
        (f64::from(d) / denom) as f32
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::float_cmp
    )] // test fixtures and exact bit checks
    use super::*;
    use crate::Enabled;
    use crate::specs::{F32_AXPY, F32_DOT};

    #[test]
    fn wrappers_match_portable_on_both_sides_of_min_len() {
        let a: Vec<f32> = (0..1000)
            .map(|i| ((i * 17) % 97) as f32 / 97.0 - 0.5)
            .collect();
        let b: Vec<f32> = (0..1000)
            .map(|i| ((i * 31) % 89) as f32 / 89.0 - 0.5)
            .collect();
        for n in [0usize, 1, 31, 32, 33, 127, 128, 999] {
            let da = dot(&a[..n], &b[..n]);
            let pa = f32_dot::dot_portable(&a[..n], &b[..n]);
            assert!(
                F32_DOT.class.within_bound(f64::from(pa), da),
                "dot n={n}: {da} vs {pa}"
            );
            let mut y = a[..n].to_vec();
            let mut yp = a[..n].to_vec();
            axpy(&mut y, 0.75, &b[..n]);
            f32_axpy::axpy_portable(&mut yp, 0.75, &b[..n]);
            for i in 0..n {
                assert!(
                    F32_AXPY.class.within_bound(f64::from(yp[i]), y[i]),
                    "axpy n={n} [{i}]"
                );
            }
            let l = l2sq(&a[..n]);
            let lp = f32_l2sq::l2sq_portable(&a[..n]);
            assert!((l - lp).abs() <= 1e-9, "l2sq n={n}: {l} vs {lp}");
        }
        // Cosine fast is 1 for identical non-zero vectors and 0 for a zero vector.
        assert!((cosine_fast(&a[..200], &a[..200]) - 1.0).abs() < 1e-5);
        assert_eq!(cosine_fast(&vec![0.0; 100], &b[..100]), 0.0);
        assert!(cosine_fast(&[f32::NAN; 64], &[1.0; 64]).is_nan());
    }

    #[test]
    fn error_bound_covers_measured_dot_drift() {
        let bound = dot_error_bound(1024);
        assert!((1e-4..3e-4).contains(&bound), "{bound}");
        let a: Vec<f32> = (0..1024)
            .map(|i| ((i * 17) % 97) as f32 / 97.0 - 0.5)
            .collect();
        let b: Vec<f32> = (0..1024)
            .map(|i| ((i * 31) % 89) as f32 / 89.0 - 0.5)
            .collect();
        let fast = dot(&a, &b);
        let portable = f32_dot::dot_portable(&a, &b);
        assert!((f64::from(fast) - f64::from(portable)).abs() <= bound);
    }

    #[test]
    fn disable_all_keeps_results_within_bound() {
        let en = crate::DisableList::parse("all").enabled();
        assert!(en.set().is_empty());
        let (f, c) = F32_DOT.resolve(en);
        assert!(c.is_portable());
        let a = vec![0.25f32; 100];
        let b = vec![0.5f32; 100];
        let want = f32_dot::dot_portable(&a, &b);
        assert_eq!(f(&a, &b).to_bits(), want.to_bits());
        let (_, best) = F32_DOT.resolve(Enabled::detected());
        assert_eq!(best.kernel, "f32-dot-fast");
    }
}
