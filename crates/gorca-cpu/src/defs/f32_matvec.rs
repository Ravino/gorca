// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-matvec` and `f32-matvec-t`: row-major matrix-vector products (ADR-0038 section 2.2).
//!
//! `f32-matvec(a, x, y, m, n)`: `a` is `m x n` row-major (stride `n`), `x` has at least `n`
//! elements, `y` at least `m`; `y[i] = sum_j a[i*n + j] * x[j]` in fixed left-to-right order.
//! `f32-matvec-t(a, y, x, m, n)`: `x[j] = sum_i a[i*n + j] * y[i]`.
//!
//! Serves: GRU gates, projections `W_m x`, SOM codebook BMU cost vector (`K x D . x`), BPTT
//! gradients (transposed variant). Both are `Bounded` (domain entries `|.| <= 1`, `m, n <= 4096`:
//! within `max_ulp * ulp(oracle)` or `max_abs` of an f64 oracle). A dimension mismatch fails
//! closed: the call does nothing and leaves the output untouched.

use crate::Impl;
use crate::class::KernelClass;
use crate::defs::f32_dot::dot_portable;
use crate::kernel_spec;

/// `a.len() >= m*n`, `x.len() >= n`, `y.len() >= m`.
#[must_use]
pub(crate) fn matvec_ok(a: &[f32], x: &[f32], y: &[f32], m: usize, n: usize) -> bool {
    a.len() >= m.saturating_mul(n) && x.len() >= n && y.len() >= m
}

/// `a.len() >= m*n`, `y.len() >= m`, `x.len() >= n`.
#[must_use]
pub(crate) fn matvec_t_ok(a: &[f32], y: &[f32], x: &[f32], m: usize, n: usize) -> bool {
    a.len() >= m.saturating_mul(n) && y.len() >= m && x.len() >= n
}

/// Specification of `f32-matvec`: one fixed-order dot product per row.
pub fn matvec_portable(a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) {
    if !matvec_ok(a, x, y, m, n) {
        return;
    }
    for i in 0..m {
        y[i] = dot_portable(&a[i * n..(i + 1) * n], x);
    }
}

/// Specification of `f32-matvec-t`: per output column, accumulate over rows in ascending order.
pub fn matvec_t_portable(a: &[f32], y: &[f32], x: &mut [f32], m: usize, n: usize) {
    if !matvec_t_ok(a, y, x, m, n) {
        return;
    }
    for v in &mut x[..n] {
        *v = 0.0;
    }
    for i in 0..m {
        let yi = y[i];
        let row = &a[i * n..(i + 1) * n];
        for j in 0..n {
            x[j] += row[j] * yi;
        }
    }
}

/// Shared tier-2 body for `f32-matvec`: each row uses the wide dot body.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn matvec_body_wide(a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) {
    if !matvec_ok(a, x, y, m, n) {
        return;
    }
    for i in 0..m {
        y[i] = crate::defs::f32_dot::dot_body_wide(&a[i * n..(i + 1) * n], x);
    }
}

type MatvecFn = fn(&[f32], &[f32], &mut [f32], usize, usize);

kernel_spec!(pub static MATVEC_SPEC: MatvecFn = {
    id: "f32-matvec",
    portable: matvec_portable,
    min_len: 256,
    class: KernelClass::Bounded { max_ulp: 64, max_abs: 1e-3 },
    impls: MATVEC_IMPLS,
});

type MatvecTFn = fn(&[f32], &[f32], &mut [f32], usize, usize);

kernel_spec!(pub static MATVEC_T_SPEC: MatvecTFn = {
    id: "f32-matvec-t",
    portable: matvec_t_portable,
    min_len: 1024,
    class: KernelClass::Bounded { max_ulp: 64, max_abs: 1e-3 },
    impls: MATVEC_T_IMPLS,
});

#[cfg(target_arch = "x86_64")]
const MATVEC_IMPLS: &[Impl<MatvecFn>] = &[
    crate::arch::f32_matvec_x86::matvec_avx2_fma::IMPL,
    crate::arch::f32_matvec_x86::matvec_avx2::IMPL,
    crate::arch::f32_matvec_x86::matvec_avx::IMPL,
    crate::arch::f32_matvec_x86::matvec_sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const MATVEC_IMPLS: &[Impl<MatvecFn>] = &[crate::arch::neon_f32::matvec_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const MATVEC_IMPLS: &[Impl<MatvecFn>] = &[];

#[cfg(target_arch = "x86_64")]
const MATVEC_T_IMPLS: &[Impl<MatvecTFn>] = &[
    crate::arch::f32_matvec_x86::matvec_t_avx2_fma::IMPL,
    crate::arch::f32_matvec_x86::matvec_t_avx2::IMPL,
    crate::arch::f32_matvec_x86::matvec_t_avx::IMPL,
    crate::arch::f32_matvec_x86::matvec_t_sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const MATVEC_T_IMPLS: &[Impl<MatvecTFn>] = &[crate::arch::neon_f32::matvec_t_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const MATVEC_T_IMPLS: &[Impl<MatvecTFn>] = &[];

#[cfg(test)]
mod tests {
    #![allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::float_cmp
    )] // test fixtures and exact bit checks
    use super::*;
    use crate::defs::testutil::runnable;
    use proptest::prelude::*;

    fn oracle_matvec(a: &[f32], x: &[f32], m: usize, n: usize) -> Vec<f64> {
        (0..m)
            .map(|i| {
                let mut s = 0.0f64;
                for j in 0..n {
                    s += f64::from(a[i * n + j]) * f64::from(x[j]);
                }
                s
            })
            .collect()
    }

    fn oracle_matvec_t(a: &[f32], y: &[f32], m: usize, n: usize) -> Vec<f64> {
        (0..n)
            .map(|j| {
                let mut s = 0.0f64;
                for i in 0..m {
                    s += f64::from(a[i * n + j]) * f64::from(y[i]);
                }
                s
            })
            .collect()
    }

    fn check(a: &[f32], x: &[f32], y: &[f32], m: usize, n: usize) {
        let wm = oracle_matvec(a, x, m, n);
        for (name, f) in runnable(&MATVEC_SPEC) {
            let mut out = y.to_vec();
            f(a, x, &mut out, m, n);
            for i in 0..m {
                assert!(
                    MATVEC_SPEC.class.within_bound(wm[i], out[i]),
                    "{name} row {i}: got {:e} oracle {:e}",
                    out[i],
                    wm[i]
                );
            }
            assert_eq!(&out[m..], &y[m..], "{name} output past m");
        }
        let wt = oracle_matvec_t(a, y, m, n);
        for (name, f) in runnable(&MATVEC_T_SPEC) {
            let mut out = x.to_vec();
            f(a, y, &mut out, m, n);
            for j in 0..n {
                assert!(
                    MATVEC_T_SPEC.class.within_bound(wt[j], out[j]),
                    "{name} col {j}: got {:e} oracle {:e}",
                    out[j],
                    wt[j]
                );
            }
            assert_eq!(&out[n..], &x[n..], "{name} output past n");
        }
    }

    fn rand_vec(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s
                    .wrapping_mul(2_862_933_555_777_941_757)
                    .wrapping_add(3_037_000_493);
                ((s >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn shapes_tails_and_alignments() {
        for (m, n) in [
            (0usize, 0usize),
            (0, 5),
            (5, 0),
            (1, 1),
            (1, 7),
            (7, 1),
            (3, 5),
            (8, 8),
            (8, 9),
            (9, 8),
            (16, 33),
            (33, 17),
            (64, 64),
        ] {
            let a = rand_vec(m * n, (m * 1000 + n) as u64);
            let x = rand_vec(n, 11);
            let y = rand_vec(m, 13);
            check(&a, &x, &y, m, n);
        }
        // Mismatched lengths fail closed (outputs unchanged).
        let a = rand_vec(12, 1);
        let x = rand_vec(4, 2);
        let mut y = rand_vec(3, 3);
        let before = y.clone();
        for (name, f) in runnable(&MATVEC_SPEC) {
            f(&a, &x, &mut y, 4, 3);
            assert_eq!(y, before, "{name} should fail closed on short a");
            f(&a[..2], &x, &mut y, 4, 3);
            assert_eq!(y, before, "{name} should fail closed on short a");
        }
        for (name, f) in runnable(&MATVEC_T_SPEC) {
            let mut out = x.clone();
            let before = out.clone();
            f(&a, &y, &mut out, 4, 3);
            assert_eq!(out, before, "{name} should fail closed");
        }
        // Alignment: every start offset of both operands.
        let big = rand_vec(1000, 42);
        for off in 0..=64 {
            let m = 5;
            let n = 13;
            check(
                &big[off..off + m * n],
                &big[off..off + n],
                &rand_vec(m, 5),
                m,
                n,
            );
        }
    }

    #[test]
    fn special_values() {
        let small = f32::from_bits(1);
        let a = [0.0f32, -0.0, small, 1.0, -1.0, f32::NAN];
        let x = [1.0f32, 0.0, -1.0];
        check(&a, &x, &[0.0; 2], 2, 3);
        check(&a, &[small, -small, 0.5], &[f32::NAN, 0.0], 2, 3);
        check(&a, &[f32::INFINITY, 1.0, -1.0], &[0.0; 2], 2, 3);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]
        #[test]
        fn random_matrices(
            m in 0usize..=24,
            n in 0usize..=40,
            a in proptest::collection::vec(-1.0f32..=1.0, 0..=960),
            x in proptest::collection::vec(-1.0f32..=1.0, 0..=40),
            y in proptest::collection::vec(-1.0f32..=1.0, 0..=24),
        ) {
            if a.len() < m * n {
                return Ok(());
            }
            let mut xv = x;
            xv.resize(n, 0.5);
            let mut yv = y;
            yv.resize(m, -0.5);
            check(&a[..m * n], &xv, &yv, m, n);
        }
    }
}
