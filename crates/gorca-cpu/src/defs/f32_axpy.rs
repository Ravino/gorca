// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-axpy`: `y += a * x` elementwise (ADR-0038 section 2.2).
//!
//! Serves: weighted sums, SOM sufficient statistics, gradient accumulation, residual enrichment.
//! Portable specification: `y[i] += a * x[i]` for `i < min(y.len(), x.len())` with separate
//! multiply and add (no FMA). Dispatched implementations may use FMA, so the class is `Bounded`
//! (domain `|y|, |a|, |x| <= 1`: within `max_ulp * ulp(oracle)` or `max_abs`).

use crate::Impl;
use crate::class::KernelClass;
use crate::kernel_spec;

/// Specification: `y[i] += a * x[i]` over the common prefix, separate multiply and add.
pub fn axpy_portable(y: &mut [f32], a: f32, x: &[f32]) {
    let n = y.len().min(x.len());
    for i in 0..n {
        y[i] += a * x[i];
    }
}

/// Shared tier-2 body: flat elementwise loop compiled inside the feature-enabled caller, so
/// LLVM autovectorises it to `xmm`/`ymm`/NEON (the earlier 8-lane chunk form compiled poorly
/// under SSE4.1: it was 2x slower than the portable body).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn axpy_body_wide(y: &mut [f32], a: f32, x: &[f32]) {
    let n = y.len().min(x.len());
    for (yi, xi) in y[..n].iter_mut().zip(&x[..n]) {
        *yi += a * *xi;
    }
}

type AxpyFn = fn(&mut [f32], f32, &[f32]);

kernel_spec!(pub static SPEC: AxpyFn = {
    id: "f32-axpy",
    portable: axpy_portable,
    min_len: 64,
    class: KernelClass::Bounded { max_ulp: 4, max_abs: 4e-7 },
    impls: IMPLS,
});

#[cfg(target_arch = "x86_64")]
const IMPLS: &[Impl<AxpyFn>] = &[
    crate::arch::f32_axpy_x86::avx2_fma::IMPL,
    crate::arch::f32_axpy_x86::avx2::IMPL,
    crate::arch::f32_axpy_x86::avx::IMPL,
    crate::arch::f32_axpy_x86::sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const IMPLS: &[Impl<AxpyFn>] = &[crate::arch::neon_f32::axpy_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const IMPLS: &[Impl<AxpyFn>] = &[];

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

    fn check(y: &[f32], a: f32, x: &[f32]) {
        let n = y.len().min(x.len());
        let oracle: Vec<f64> = (0..n)
            .map(|i| f64::from(y[i]) + f64::from(a) * f64::from(x[i]))
            .collect();
        for (name, f) in runnable(&SPEC) {
            let mut got = y.to_vec();
            f(&mut got, a, x);
            for i in 0..n {
                assert!(
                    SPEC.class.within_bound(oracle[i], got[i]),
                    "{name}[{i}]: got {:e} oracle {:e}",
                    got[i],
                    oracle[i]
                );
            }
            // Elements past the common prefix are untouched.
            assert_eq!(&got[n..], &y[n..], "{name}");
        }
    }

    #[test]
    fn edge_lengths_alignments_and_specials() {
        let y0: Vec<f32> = (0..300).map(|i| (i as f32 - 150.0) / 300.0).collect();
        let x0: Vec<f32> = (0..300)
            .map(|i| ((i * 7) % 301) as f32 / 300.0 - 0.5)
            .collect();
        for off in 0..=64 {
            for len in 0..=130 {
                check(&y0[off..off + len], 0.75, &x0[off..off + len]);
            }
        }
        check(&y0[..200], -1.0, &x0[..17]);
        check(&y0[..17], 2.0, &x0[..200]);
        let small = f32::from_bits(1);
        for a in [0.0, -0.0, small, -small, 0.5, -1.0, f32::NAN, f32::INFINITY] {
            check(
                &[0.0, -0.0, small, 1.0, -1.0],
                a,
                &[0.0, small, -1.0, 0.5, -0.25],
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]
        #[test]
        fn random_vectors(
            y in proptest::collection::vec(-1.0f32..=1.0, 0..=400),
            a in -1.0f32..=1.0,
            x in proptest::collection::vec(-1.0f32..=1.0, 0..=400),
        ) {
            check(&y, a, &x);
        }
    }
}
