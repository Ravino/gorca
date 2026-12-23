// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-softmax-masked`: stable masked softmax in place (ADR-0038 section 2.2).
//!
//! `scores` is transformed in place; `mask[i] == true` keeps entry `i`, `false` sets it to
//! `0.0`. A mask shorter than `scores` fails closed (the call does nothing); a longer mask is
//! ignored past `scores.len()`. The maximum is taken over kept entries only and subtracted
//! before exponentiation (stable). No kept entry produces all zeros. If any kept score is NaN,
//! every kept output is NaN and masked outputs are 0 (IEEE propagation); non-finite maxima
//! propagate NaN the same way in every implementation.
//!
//! Class: `Bounded` on values (within the declared bound of an f64 oracle); the argmax and the
//! ordering of kept outputs match the portable order for finite inputs (monotonic
//! approximation). Serves the model candidate head; never used for coverage decisions.

use crate::Impl;
use crate::class::KernelClass;
use crate::defs::f32_elem::{exp_lane, exp_portable};
use crate::kernel_spec;

/// Specification of `f32-softmax-masked`.
pub fn softmax_masked_portable(scores: &mut [f32], mask: &[bool]) {
    if mask.len() < scores.len() {
        return;
    }
    let mut max = f32::NEG_INFINITY;
    let mut any = false;
    let mut has_nan = false;
    for i in 0..scores.len() {
        if !mask[i] {
            continue;
        }
        let s = scores[i];
        if s.is_nan() {
            has_nan = true;
        } else if !any || s > max {
            max = s;
            any = true;
        }
    }
    if has_nan {
        for i in 0..scores.len() {
            scores[i] = if mask[i] { f32::NAN } else { 0.0 };
        }
        return;
    }
    if !any {
        for s in scores.iter_mut() {
            *s = 0.0;
        }
        return;
    }
    let mut sum = 0.0f32;
    for i in 0..scores.len() {
        if mask[i] {
            let e = exp_portable(scores[i] - max);
            scores[i] = e;
            sum += e;
        } else {
            scores[i] = 0.0;
        }
    }
    for i in 0..scores.len() {
        if mask[i] {
            scores[i] /= sum;
        }
    }
}

/// Shared tier-2 body: 8-lane chunks for the exponentiation and sum; fixed index order for
/// the scalar sum, so the result stays close to the portable function.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn softmax_masked_body_wide(scores: &mut [f32], mask: &[bool]) {
    if mask.len() < scores.len() {
        return;
    }
    let mut max = f32::NEG_INFINITY;
    let mut any = false;
    let mut has_nan = false;
    for i in 0..scores.len() {
        if !mask[i] {
            continue;
        }
        let s = scores[i];
        if s.is_nan() {
            has_nan = true;
        } else if !any || s > max {
            max = s;
            any = true;
        }
    }
    if has_nan || !any || !max.is_finite() {
        softmax_masked_portable(scores, mask);
        return;
    }
    let mut sum = 0.0f32;
    let n = scores.len();
    let (sc, sr) = scores.as_chunks_mut::<8>();
    let (mc, mr) = mask[..n].as_chunks::<8>();
    for (c, m) in sc.iter_mut().zip(mc) {
        if m.iter().all(|k| !*k) {
            c.fill(0.0);
        } else if m.iter().all(|k| *k) {
            let mut e = [0.0f32; 8];
            for (ej, &cj) in e.iter_mut().zip(c.iter()) {
                *ej = exp_lane(cj - max);
            }
            for (cj, &ej) in c.iter_mut().zip(e.iter()) {
                *cj = ej;
                sum += ej;
            }
        } else {
            for j in 0..8 {
                if m[j] {
                    let e = exp_lane(c[j] - max);
                    c[j] = e;
                    sum += e;
                } else {
                    c[j] = 0.0;
                }
            }
        }
    }
    for (s, k) in sr.iter_mut().zip(mr.iter()) {
        if *k {
            let e = exp_lane(*s - max);
            *s = e;
            sum += e;
        } else {
            *s = 0.0;
        }
    }
    for (s, k) in scores.iter_mut().zip(mask[..n].iter()) {
        if *k {
            *s /= sum;
        } else {
            *s = 0.0;
        }
    }
}

type SoftmaxFn = fn(&mut [f32], &[bool]);

kernel_spec!(pub static SPEC: SoftmaxFn = {
    id: "f32-softmax-masked",
    portable: softmax_masked_portable,
    min_len: 32,
    class: KernelClass::Bounded { max_ulp: 64, max_abs: 1e-5 },
    impls: IMPLS,
});

#[cfg(target_arch = "x86_64")]
const IMPLS: &[Impl<SoftmaxFn>] = &[
    crate::arch::f32_softmax_x86::avx2_fma::IMPL,
    crate::arch::f32_softmax_x86::avx2::IMPL,
    crate::arch::f32_softmax_x86::avx::IMPL,
    crate::arch::f32_softmax_x86::sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const IMPLS: &[Impl<SoftmaxFn>] = &[crate::arch::neon_f32::softmax_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const IMPLS: &[Impl<SoftmaxFn>] = &[];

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

    fn oracle(scores: &[f32], mask: &[bool]) -> Vec<f64> {
        let mut out = vec![0.0f64; scores.len()];
        if mask.len() < scores.len() {
            return scores.iter().map(|&x| f64::from(x)).collect();
        }
        let mut max = f64::NEG_INFINITY;
        let mut any = false;
        let mut has_nan = false;
        for i in 0..scores.len() {
            if !mask[i] {
                continue;
            }
            if scores[i].is_nan() {
                has_nan = true;
            } else {
                max = max.max(f64::from(scores[i]));
                any = true;
            }
        }
        if has_nan || (any && !max.is_finite()) {
            for i in 0..scores.len() {
                if mask[i] {
                    out[i] = f64::NAN;
                }
            }
            return out;
        }
        if !any {
            return out;
        }
        let mut sum = 0.0f64;
        for i in 0..scores.len() {
            if mask[i] {
                let e = (f64::from(scores[i]) - max).exp();
                out[i] = e;
                sum += e;
            }
        }
        for v in &mut out {
            *v /= sum;
        }
        out
    }

    fn check(scores: &[f32], mask: &[bool]) {
        let want = oracle(scores, mask);
        let finite_oracle = want.iter().all(|v| v.is_finite())
            && mask.len() >= scores.len()
            && scores
                .iter()
                .enumerate()
                .all(|(i, &s)| !mask[i] || !s.is_nan());
        for (name, f) in runnable(&SPEC) {
            let mut got = scores.to_vec();
            f(&mut got, mask);
            for i in 0..got.len() {
                if mask.len() < scores.len() {
                    assert_eq!(got[i].to_bits(), scores[i].to_bits(), "{name}");
                } else if finite_oracle && mask[i] {
                    assert!(
                        SPEC.class.within_bound(want[i], got[i]),
                        "{name}[{i}]: got {:e} oracle {:e}",
                        got[i],
                        want[i]
                    );
                } else if finite_oracle && !mask[i] {
                    assert_eq!(got[i], 0.0, "{name}[{i}] masked");
                } else {
                    // NaN / non-finite edge: every implementation propagates the same way.
                    assert_eq!(got[i].is_nan(), want[i].is_nan(), "{name}[{i}] nan parity");
                }
            }
            if finite_oracle && mask.iter().any(|k| *k) {
                let sum: f32 = got.iter().sum();
                assert!((sum - 1.0).abs() < 1e-4, "{name} sum {sum}");
                // Argmax of the kept entries matches the input score order.
                let arg = got
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask[*i])
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .map(|(i, _)| i);
                let want_arg = scores
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask[*i])
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .map(|(i, _)| i);
                assert_eq!(arg, want_arg, "{name} argmax");
            }
        }
    }

    #[test]
    fn masks_lengths_and_specials() {
        let base: Vec<f32> = (0..200).map(|i| (i as f32) * 0.1 - 10.0).collect();
        for len in 0..=140usize {
            let s = &base[..len];
            let all = vec![true; len];
            let none = vec![false; len];
            check(s, &all);
            check(s, &none);
            let half: Vec<bool> = (0..len).map(|i| i % 2 == 0).collect();
            check(s, &half);
            if len > 0 {
                check(s, &all[..len - 1]); // short mask fails closed
            }
        }
        for off in 0..=64 {
            let s = base[off..off + 64].to_vec();
            let mut m = vec![false; 64];
            for (i, v) in m.iter_mut().enumerate() {
                *v = i % 3 != 0;
            }
            check(&s, &m);
        }
        // All equal, ties, wide range, NaN, infinities.
        check(&[5.0; 40], &[true; 40]);
        check(&[1.0, 2.0, 2.0, 1.0], &[true; 4]);
        check(&[-1000.0, 0.0, 1000.0], &[true; 3]);
        check(&[f32::NAN, 1.0, 2.0], &[true, true, true]);
        check(&[f32::NAN, 1.0, 2.0], &[false, true, true]);
        check(&[f32::INFINITY, 1.0], &[true, true]);
        check(&[f32::NEG_INFINITY, f32::NEG_INFINITY], &[true, true]);
        check(&[], &[]);
        check(&[1.0, 2.0], &[]); // short mask: no-op
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]
        #[test]
        fn random_scores_and_masks(
            s in proptest::collection::vec(-50.0f32..=50.0, 0..=300),
            m in proptest::collection::vec(any::<bool>(), 0..=300),
        ) {
            let mask: Vec<bool> = if m.len() == s.len() {
                m
            } else {
                vec![true; s.len()]
            };
            check(&s, &mask);
        }
    }
}
