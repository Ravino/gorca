// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-l2sq`: squared L2 norm accumulated in `f64` (ADR-0038 section 2.2, optional kernel).
//!
//! Serves: prototype norms, quantisation-error measurement. Portable specification: fixed
//! left-to-right `f64` accumulation `sum f64(x)^2` (identical to `gorca_vector::norm_f64`
//! without the square root). Dispatched implementations use 4 independent `f64` lanes; the
//! class is `Bounded` (domain `|x| <= 1`, length <= 4096: within `max_abs = 1e-9` of the f64
//! oracle).

use crate::Impl;
use crate::class::KernelClass;
use crate::kernel_spec;

/// Specification: fixed left-to-right `f64` accumulation.
#[must_use]
pub fn l2sq_portable(v: &[f32]) -> f64 {
    let mut sum = 0.0f64;
    for &x in v {
        let x = f64::from(x);
        sum += x * x;
    }
    sum
}

/// Shared tier-2 body: four independent `f64` accumulators over 4-wide chunks.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn l2sq_body_wide(v: &[f32]) -> f64 {
    let (chunks, rest) = v.as_chunks::<4>();
    let mut acc = [0.0f64; 4];
    for c in chunks {
        for j in 0..4 {
            let x = f64::from(c[j]);
            acc[j] += x * x;
        }
    }
    let mut sum = 0.0f64;
    for a in acc {
        sum += a;
    }
    for &x in rest {
        let x = f64::from(x);
        sum += x * x;
    }
    sum
}

type L2Fn = fn(&[f32]) -> f64;

kernel_spec!(pub static SPEC: L2Fn = {
    id: "f32-l2sq",
    portable: l2sq_portable,
    min_len: 32,
    class: KernelClass::Bounded { max_ulp: 0, max_abs: 1e-9 },
    impls: IMPLS,
});

#[cfg(target_arch = "x86_64")]
const IMPLS: &[Impl<L2Fn>] = &[
    crate::arch::f32_l2sq_x86::avx2_fma::IMPL,
    crate::arch::f32_l2sq_x86::avx2::IMPL,
    crate::arch::f32_l2sq_x86::avx::IMPL,
    crate::arch::f32_l2sq_x86::sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const IMPLS: &[Impl<L2Fn>] = &[crate::arch::neon_f32::l2sq_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const IMPLS: &[Impl<L2Fn>] = &[];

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

    fn oracle(v: &[f32]) -> f64 {
        let mut s = 0.0f64;
        for &x in v {
            let x = f64::from(x);
            s += x * x;
        }
        s
    }

    fn check(v: &[f32]) {
        let want = oracle(v);
        let bound = SPEC.class.bound().map_or(1e-9, |(_, a)| f64::from(a));
        for (name, f) in runnable(&SPEC) {
            let got = f(v);
            if want.is_nan() || got.is_nan() {
                assert!(
                    want.is_nan() && got.is_nan(),
                    "{name}: got {got:e} oracle {want:e}"
                );
            } else if want.is_infinite() || got.is_infinite() {
                assert_eq!(got, want, "{name}: non-finite mismatch");
            } else {
                assert!(
                    (got - want).abs() <= bound,
                    "{name}: got {got:e} oracle {want:e} len {}",
                    v.len()
                );
            }
        }
    }

    #[test]
    fn lengths_alignments_and_specials() {
        let base: Vec<f32> = (0..300).map(|i| (i as f32) / 300.0 - 0.5).collect();
        for off in 0..=64 {
            for len in 0..=130 {
                check(&base[off..off + len]);
            }
        }
        for n in [256usize, 512, 1024, 4096] {
            check(&vec![0.25f32; n]);
        }
        let small = f32::from_bits(1);
        for x in [
            small,
            -small,
            0.0,
            -0.0,
            f32::MIN_POSITIVE,
            1.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
        ] {
            check(&[x, 1.0, -0.5]);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]
        #[test]
        fn random_vectors(v in proptest::collection::vec(-1.0f32..=1.0, 0..=600)) {
            check(&v);
        }
    }
}
