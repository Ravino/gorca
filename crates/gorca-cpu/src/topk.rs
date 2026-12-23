// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-topk` wrapper (ADR-0038 section 2.3, CD-2): below `min_len` the portable selection
//! runs inline, above it the resolved implementation runs through the table.
//!
//! Order is exact (score descending, ties by index ascending); NaN scores are skipped. Both
//! paths produce the same `(u32, f32)` sequence.

use crate::defs::f32_topk;
use crate::table::kernels;

/// Write up to `min(k, out.len(), scores.len())` non-NaN entries of `scores` into `out`,
/// ordered by score descending and index ascending; returns the number written.
pub fn topk(scores: &[f32], k: usize, out: &mut [(u32, f32)]) -> usize {
    let k = k.min(out.len());
    if k == 0 || scores.is_empty() {
        return 0;
    }
    if scores.len() < f32_topk::SPEC.min_len {
        f32_topk::topk_portable(scores, k, out)
    } else {
        (kernels().f32_topk)(scores, k, out)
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
    fn wrapper_matches_portable_and_ties_are_stable() {
        let scores: Vec<f32> = (0..300).map(|i| ((i * 53) % 17) as f32 * 0.25).collect();
        for n in [0usize, 1, 63, 64, 65, 299] {
            for k in [0usize, 1, 5, 16, 64] {
                let mut out = vec![(u32::MAX, f32::NAN); k];
                let got = topk(&scores[..n], k, &mut out);
                let mut want = vec![(u32::MAX, f32::NAN); k];
                let want_n = f32_topk::topk_portable(&scores[..n], k, &mut want);
                assert_eq!(got, want_n);
                assert_eq!(out[..got], want[..want_n], "n={n} k={k}");
                // Indices ascending among equal scores.
                for w in out[..got].windows(2) {
                    assert!(w[0].1 > w[1].1 || (w[0].1 == w[1].1 && w[0].0 < w[1].0));
                }
            }
        }
        // Short output slice caps the result.
        let mut out = [(u32::MAX, f32::NAN); 2];
        assert_eq!(topk(&scores[..100], 10, &mut out), 2);
    }
}
