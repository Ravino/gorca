// SPDX-License-Identifier: GPL-3.0-or-later
//! Matrix kernels with their length thresholds applied (ADR-0038 section 2.3, CD-2).
//!
//! All three kernels are `Bounded` and fail closed on a dimension mismatch (the call leaves
//! the output untouched). They serve GRU gates/projections, SOM codebook BMU cost vectors
//! (`matvec`), BPTT gradients (`matvec_t`) and small batch projection/training (`gemm_small`).
//! `gemm_small` is deferred by ADR-0038 Q-C5 until the 0.8b3 profile shows batch cost; it is
//! present so the profile can measure it and is not wired into a caller yet.

use crate::defs::{f32_gemm_small, f32_matvec};
use crate::table::kernels;

/// `y[i] = sum_j a[i*n + j] * x[j]` for an `m x n` row-major `a` (bounded). Fails closed
/// (does nothing) when `a.len() < m*n`, `x.len() < n` or `y.len() < m`.
pub fn matvec(a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) {
    if !f32_matvec::matvec_ok(a, x, y, m, n) || m == 0 || n == 0 {
        return;
    }
    if m.saturating_mul(n) < f32_matvec::MATVEC_SPEC.min_len {
        f32_matvec::matvec_portable(a, x, y, m, n);
    } else {
        (kernels().f32_matvec)(a, x, y, m, n);
    }
}

/// `x[j] = sum_i a[i*n + j] * y[i]` for an `m x n` row-major `a` (bounded). Fails closed when
/// `a.len() < m*n`, `y.len() < m` or `x.len() < n`.
pub fn matvec_t(a: &[f32], y: &[f32], x: &mut [f32], m: usize, n: usize) {
    if !f32_matvec::matvec_t_ok(a, y, x, m, n) || m == 0 || n == 0 {
        return;
    }
    if m.saturating_mul(n) < f32_matvec::MATVEC_T_SPEC.min_len {
        f32_matvec::matvec_t_portable(a, y, x, m, n);
    } else {
        (kernels().f32_matvec_t)(a, y, x, m, n);
    }
}

/// Conservative absolute error bound between [`matvec_t`] and the canonical fixed-order `f32`
/// column sum for unit-domain inputs (`dim` rows), derived from the declared `f32-matvec-t`
/// class bound plus canonical rounding. This is the blocked-SoA screening margin (ADR-0038
/// NC-3) used by `gorca_vector`; it is not a runtime dispatch choice.
#[must_use]
#[allow(clippy::cast_precision_loss)] // dim is bounded by the kernel domain (<= 4096)
pub fn matvec_t_error_bound(dim: usize) -> f64 {
    let class = f32_matvec::MATVEC_T_SPEC
        .class
        .abs_error_bound(1.0)
        .unwrap_or(0.0);
    class + (dim as f64 + 2.0) * f64::from(f32::EPSILON)
}

/// `c[i*n + j] = sum_p a[i*k + p] * b[p*n + j]` for row-major `m x k`, `k x n`, `m x n`
/// (bounded). Fails closed when any operand is shorter than its shape.
pub fn gemm_small(a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) {
    if !f32_gemm_small::gemm_ok(a, b, c, m, n, k) || m == 0 || n == 0 {
        return;
    }
    let mn = m.saturating_mul(n);
    if k == 0 {
        for v in &mut c[..mn] {
            *v = 0.0;
        }
        return;
    }
    if mn < f32_gemm_small::SPEC.min_len {
        f32_gemm_small::gemm_small_portable(a, b, c, m, n, k);
    } else {
        (kernels().f32_gemm_small)(a, b, c, m, n, k);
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

    #[test]
    fn matvec_and_transpose_round_trip() {
        let (m, n) = (8usize, 9usize);
        let a: Vec<f32> = (0..m * n)
            .map(|i| ((i * 13) % 17) as f32 / 17.0 - 0.5)
            .collect();
        let x: Vec<f32> = (0..n).map(|i| i as f32 / n as f32 - 0.5).collect();
        let mut y = vec![0.0f32; m];
        matvec(&a, &x, &mut y, m, n);
        let mut x2 = vec![0.0f32; n];
        matvec_t(&a, &y, &mut x2, m, n);
        // A^T A x is not x, but the direct formulas must agree with the portable functions.
        let mut yp = vec![0.0f32; m];
        f32_matvec::matvec_portable(&a, &x, &mut yp, m, n);
        for i in 0..m {
            assert!((y[i] - yp[i]).abs() <= 1e-5, "{i}");
        }
        let mut xp = vec![0.0f32; n];
        f32_matvec::matvec_t_portable(&a, &y, &mut xp, m, n);
        for j in 0..n {
            assert!((x2[j] - xp[j]).abs() <= 1e-5, "{j}");
        }
    }

    #[test]
    fn matvec_t_bound_covers_measured_block_drift() {
        let (m, n) = (256usize, 8usize);
        let a: Vec<f32> = (0..m * n)
            .map(|i| ((i * 37) % 101) as f32 / 101.0 - 0.5)
            .collect();
        let y: Vec<f32> = (0..m)
            .map(|i| ((i * 53) % 97) as f32 / 97.0 - 0.5)
            .collect();
        let mut fast = [0.0f32; 8];
        matvec_t(&a, &y, &mut fast, m, n);
        let mut exact = [0.0f32; 8];
        f32_matvec::matvec_t_portable(&a, &y, &mut exact, m, n);
        let bound = matvec_t_error_bound(m);
        assert!((1e-3..2e-3).contains(&bound), "{bound}");
        for (f, e) in fast.iter().zip(exact) {
            assert!((f64::from(*f) - f64::from(e)).abs() <= bound);
        }
    }

    #[test]
    fn gemm_matches_matvec() {
        let (m, n, k) = (4usize, 5usize, 6usize);
        let a: Vec<f32> = (0..m * k)
            .map(|i| ((i * 7) % 11) as f32 / 11.0 - 0.5)
            .collect();
        let b: Vec<f32> = (0..k * n)
            .map(|i| ((i * 5) % 13) as f32 / 13.0 - 0.5)
            .collect();
        let mut c = vec![0.0f32; m * n];
        gemm_small(&a, &b, &mut c, m, n, k);
        let mut cp = vec![0.0f32; m * n];
        f32_gemm_small::gemm_small_portable(&a, &b, &mut cp, m, n, k);
        for i in 0..m * n {
            assert!((c[i] - cp[i]).abs() <= 1e-5, "{i}");
        }
        // Zero-sized shapes and mismatches fail closed.
        let mut c2 = vec![1.0f32; m * n];
        gemm_small(&a, &b[..3], &mut c2, m, n, k);
        assert!(c2.iter().all(|x| *x == 1.0));
        gemm_small(&a, &b, &mut c2, 0, n, k);
        assert!(c2.iter().all(|x| *x == 1.0));
        gemm_small(&a, &b, &mut c2, m, 0, k);
        assert!(c2.iter().all(|x| *x == 1.0));
        // k == 0 produces an all-zero product when shapes fit.
        let mut c3 = vec![5.0f32; m * n];
        gemm_small(&[], &[], &mut c3, m, n, 0);
        assert!(c3.iter().all(|x| *x == 0.0));
    }
}
