// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-dot-fast`: dot product of two `f32` slices (ADR-0038 section 2.2).
//!
//! Serves: exact-preserving kNN/content fused scans (screening), SOM BMU, GRU gate matvec inner
//! loop. Portable specification: fixed left-to-right `f32` accumulation over the common prefix,
//! identical to `gorca_vector::dot` (NC-2). The dispatched implementations may reorder the
//! accumulation and use FMA, so the class is `Bounded`: within the declared domain (unit-norm
//! vectors and activations, `|x| <= 1`, length <= 4096) the result is within
//! `max(max_ulp * ulp(oracle), max_abs)` of an `f64` oracle. Only exact-preserving screening
//! (ADR-0038 NC-3) may use it for decisions.

use crate::Impl;
use crate::class::KernelClass;
use crate::kernel_spec;

/// Specification: fixed left-to-right `f32` accumulation over the common prefix.
#[must_use]
pub fn dot_portable(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut sum = 0.0f32;
    for i in 0..n {
        sum += a[i] * b[i];
    }
    sum
}

/// Shared tier-2 body: eight independent scalar accumulators over fixed 8-wide chunks. Compiled
/// inside a feature-enabled caller (SSE4.1/AVX/AVX2) it vectorises to `xmm`/`ymm`; the
/// reduction order (lane sums in index order, then the tail) is deterministic for a given tier.
// Required by ADR-0027 2.2: the body must be compiled inside each feature-enabled caller.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn dot_body_wide(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let (av, ar) = a.as_chunks::<8>();
    let (bv, br) = b.as_chunks::<8>();
    let mut acc = [0.0f32; 8];
    for (x, y) in av.iter().zip(bv) {
        for j in 0..8 {
            acc[j] += x[j] * y[j];
        }
    }
    let mut sum = 0.0f32;
    for v in acc {
        sum += v;
    }
    for (x, y) in ar.iter().zip(br) {
        sum += x * y;
    }
    sum
}

type DotFn = fn(&[f32], &[f32]) -> f32;

kernel_spec!(pub static SPEC: DotFn = {
    id: "f32-dot-fast",
    portable: dot_portable,
    min_len: 32,
    class: KernelClass::Bounded { max_ulp: 32, max_abs: 1e-4 },
    impls: IMPLS,
});

#[cfg(target_arch = "x86_64")]
const IMPLS: &[Impl<DotFn>] = &[
    crate::arch::f32_dot_x86::avx2_fma::IMPL,
    crate::arch::f32_dot_x86::avx2::IMPL,
    crate::arch::f32_dot_x86::avx::IMPL,
    crate::arch::f32_dot_x86::sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const IMPLS: &[Impl<DotFn>] = &[crate::arch::neon_f32::dot_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const IMPLS: &[Impl<DotFn>] = &[];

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

    pub(crate) fn oracle(a: &[f32], b: &[f32]) -> f64 {
        let n = a.len().min(b.len());
        let mut s = 0.0f64;
        for i in 0..n {
            s += f64::from(a[i]) * f64::from(b[i]);
        }
        s
    }

    fn check(a: &[f32], b: &[f32]) {
        let want = oracle(a, b);
        for (name, f) in runnable(&SPEC) {
            let got = f(a, b);
            assert!(
                SPEC.class.within_bound(want, got),
                "{name}: got {got:e} oracle {want:e} (lens {}, {})",
                a.len(),
                b.len()
            );
        }
    }

    fn ramp(n: usize, seed: u64) -> Vec<f32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (x >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn edge_lengths_alignments_and_specials() {
        let base = ramp(300, 7);
        let other = ramp(300, 99);
        for off in 0..=64 {
            for len in 0..=130 {
                check(&base[off..off + len], &other[off..off + len]);
            }
        }
        for n in [256usize, 512, 1024, 4096] {
            check(&ramp(n, n as u64), &ramp(n, n as u64 + 1));
        }
        // Mismatched lengths use the common prefix.
        check(&base[..17], &other[..200]);
        check(&base[..200], &other[..17]);
        // Special values, denormals, signed zeros, NaN and infinities.
        let small = f32::from_bits(1); // smallest subnormal
        let large = [
            0.0,
            -0.0,
            small,
            -small,
            f32::MIN_POSITIVE,
            1.0,
            -1.0,
            f32::MAX,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        let smalls = [0.0, -0.0, small, -small, 0.5, -0.5, 1.0, -1.0, f32::NAN];
        for x in large {
            for y in smalls {
                check(&[x, 1.0, 2.0], &[y, -0.5, 0.25]);
            }
        }
        // NaN propagates in the portable and FMA paths.
        assert!(dot_portable(&[f32::NAN, 1.0], &[1.0, 1.0]).is_nan());
    }

    #[test]
    fn canonical_portable_is_fixed_order() {
        let a = [0.1f32; 129];
        let b = [0.3f32; 129];
        let mut expect = 0.0f32;
        for i in 0..129 {
            expect += a[i] * b[i];
        }
        assert_eq!(dot_portable(&a, &b).to_bits(), expect.to_bits());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]
        #[test]
        fn random_unit_vectors(
            a in proptest::collection::vec(-1.0f32..=1.0, 0..=600),
            b in proptest::collection::vec(-1.0f32..=1.0, 0..=600),
        ) {
            check(&a, &b);
        }
    }
}
