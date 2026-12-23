// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-topk`: indices and scores of the `k` largest values (ADR-0038 section 2.2).
//!
//! Output order is exact: score descending, ties broken by index ascending. NaN scores are
//! skipped (never selected); `±inf` takes part normally. The function returns the number of
//! entries written (`<= min(k, out.len(), scores.len())`); entries past that are untouched.
//! Class `ExactOrder`: every implementation writes the same `(u32, f32)` sequence for the same
//! input scores.
//!
//! Serves: lazy kNN, SOM BMU selection, suggestions. The fast path keeps a sorted top-`k`
//! buffer and skips whole 8-lane blocks whose values are all `<=` the current worst score
//! (strictly greater is needed to enter: an equal later index loses the tie).

use crate::Impl;
use crate::class::KernelClass;
use crate::kernel_spec;

/// Insert one candidate into `best` (sorted score descending, index ascending).
#[inline]
pub(crate) fn accept(best: &mut Vec<(f32, u32)>, k: usize, score: f32, idx: u32) {
    if best.len() == k {
        // `best` has length >= 1 here (k >= 1).
        if let Some(&(worst, _)) = best.last()
            && score.partial_cmp(&worst) != Some(std::cmp::Ordering::Greater)
        {
            return;
        }
        best.pop();
    }
    // Equal scores keep the earlier (smaller) index first: scanning indices ascending and
    // inserting after all strictly greater scores preserves that order.
    let pos = best
        .iter()
        .position(|&(s, _)| score > s)
        .unwrap_or(best.len());
    best.insert(pos, (score, idx));
}

pub(crate) fn write_out(best: &[(f32, u32)], out: &mut [(u32, f32)]) -> usize {
    let n = best.len().min(out.len());
    for i in 0..n {
        out[i] = (best[i].1, best[i].0);
    }
    n
}

/// Specification of `f32-topk`.
pub fn topk_portable(scores: &[f32], k: usize, out: &mut [(u32, f32)]) -> usize {
    let k = k.min(out.len());
    if k == 0 {
        return 0;
    }
    let mut best: Vec<(f32, u32)> = Vec::with_capacity(k);
    for (idx, &s) in scores.iter().enumerate() {
        if s.is_nan() {
            continue;
        }
        let Ok(idx32) = u32::try_from(idx) else {
            break;
        };
        accept(&mut best, k, s, idx32);
    }
    write_out(&best, out)
}

/// Shared tier-2 body: block-skip against the current worst score, then the scalar insertion.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn topk_body_wide(scores: &[f32], k: usize, out: &mut [(u32, f32)]) -> usize {
    let k = k.min(out.len());
    if k == 0 {
        return 0;
    }
    let mut best: Vec<(f32, u32)> = Vec::with_capacity(k);
    let (chunks, rest) = scores.as_chunks::<8>();
    let mut idx = 0usize;
    for chunk in chunks {
        if best.len() == k {
            let worst = best.last().map_or(f32::NEG_INFINITY, |&(s, _)| s);
            if !chunk.iter().any(|&s| s > worst) {
                idx += 8;
                continue;
            }
        }
        for (j, &s) in chunk.iter().enumerate() {
            if s.is_nan() {
                continue;
            }
            let Ok(idx32) = u32::try_from(idx + j) else {
                return write_out(&best, out);
            };
            accept(&mut best, k, s, idx32);
        }
        idx += 8;
    }
    for (j, &s) in rest.iter().enumerate() {
        if s.is_nan() {
            continue;
        }
        let Ok(idx32) = u32::try_from(idx + j) else {
            break;
        };
        accept(&mut best, k, s, idx32);
    }
    write_out(&best, out)
}

type TopkFn = fn(&[f32], usize, &mut [(u32, f32)]) -> usize;

kernel_spec!(pub static SPEC: TopkFn = {
    id: "f32-topk",
    portable: topk_portable,
    min_len: 64,
    class: KernelClass::ExactOrder,
    impls: IMPLS,
});

#[cfg(target_arch = "x86_64")]
const IMPLS: &[Impl<TopkFn>] = &[
    crate::arch::f32_topk_x86::avx2_fma::IMPL,
    crate::arch::f32_topk_x86::avx2::IMPL,
    crate::arch::f32_topk_x86::avx::IMPL,
    crate::arch::f32_topk_x86::sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const IMPLS: &[Impl<TopkFn>] = &[crate::arch::neon_f32::topk_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const IMPLS: &[Impl<TopkFn>] = &[];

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

    fn naive_oracle(scores: &[f32], k: usize) -> Vec<(u32, f32)> {
        let mut v: Vec<(u32, f32)> = scores
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.is_nan())
            .filter_map(|(i, &s)| u32::try_from(i).ok().map(|i| (i, s)))
            .collect();
        v.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        v.truncate(k);
        v
    }

    fn check(scores: &[f32], k: usize, out_len: usize) {
        let want = naive_oracle(scores, k.min(out_len));
        for (name, f) in runnable(&SPEC) {
            let mut out = vec![(u32::MAX, f32::NAN); out_len];
            let n = f(scores, k, &mut out);
            assert_eq!(n, want.len(), "{name} count k={k} len {}", scores.len());
            assert_eq!(
                &out[..n],
                want.as_slice(),
                "{name} order k={k} len {}",
                scores.len()
            );
            // Entries past the returned count are untouched.
            for e in &out[n..] {
                assert_eq!(e.0, u32::MAX, "{name} wrote past count");
            }
        }
    }

    #[test]
    fn ties_nan_and_edges() {
        // All equal: indices ascending.
        check(&[1.0; 17], 5, 5);
        check(&[0.0, -0.0, 0.0, -0.0], 4, 4);
        // Ties across the block boundary (index 8 vs 7).
        let mut s = vec![0.5f32; 40];
        s[7] = 1.0;
        s[8] = 1.0;
        s[31] = 1.0;
        s[32] = 1.0;
        check(&s, 4, 4);
        check(&s, 1, 1);
        check(&s, 40, 40);
        check(&s, 100, 100);
        // NaN skipped, infinities ranked.
        check(
            &[
                f32::NAN,
                f32::INFINITY,
                1.0,
                f32::NEG_INFINITY,
                f32::NAN,
                2.0,
            ],
            4,
            4,
        );
        check(&[f32::NAN; 20], 5, 5);
        check(&[], 5, 5);
        check(&[1.0, 2.0], 0, 4);
        check(&[1.0, 2.0], 2, 0);
        // Output shorter than k: only out.len() entries.
        check(&[3.0, 1.0, 2.0], 10, 2);
    }

    #[test]
    fn lengths_and_alignments() {
        let base: Vec<f32> = (0..500).map(|i| ((i * 37) % 101) as f32 / 17.0).collect();
        for len in 0..=140usize {
            for k in [0usize, 1, 2, 3, 7, 8, 9, 16, 33] {
                check(&base[..len], k, k.max(1));
            }
        }
        for off in 0..=64 {
            check(&base[off..off + 130], 9, 9);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]
        #[test]
        fn random_scores(
            s in proptest::collection::vec(-10.0f32..=10.0, 0..=300),
            k in 0usize..=40,
        ) {
            check(&s, k, k.max(1));
        }

        #[test]
        fn near_ties(
            n in 0usize..=200,
            base in -1.0f32..=1.0,
            step in 0.0f32..=1e-6,
        ) {
            let s: Vec<f32> = (0..n).map(|i| base + i as f32 * step).collect();
            check(&s, 8, 8);
            // Reverse order: same values, ties must prefer the smaller index.
            let r: Vec<f32> = s.iter().rev().copied().collect();
            check(&r, 8, 8);
        }
    }
}
