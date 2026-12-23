// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-topk` on x86-64: block-skip against the current worst score with AVX (8 lanes) and
//! SSE4.1 (4 lanes) comparisons; blocks with no value strictly above the threshold are
//! dropped without extraction (`_CMP_GT_OQ`/`cmpgt` are false for NaN, so NaN lanes never
//! enter).
#![allow(unsafe_code)]
// Loads are unaligned (`loadu`): no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::x86_64::{
    _CMP_GT_OQ, _mm_cmpgt_ps, _mm_loadu_ps, _mm_movemask_ps, _mm_set1_ps, _mm256_cmp_ps,
    _mm256_loadu_ps, _mm256_movemask_ps, _mm256_set1_ps,
};

use crate::defs::f32_topk::{accept, write_out};
use crate::kernel_impl;

macro_rules! topk_avx_impl {
    ($name:ident, [$($lit:literal => $feat:ident),+ $(,)?]) => {
        kernel_impl! {
            /// AVX top-k: 8-lane threshold test against the current worst score.
            pub mod $name [$($lit => $feat),+]
                (scores: &[f32], k: usize, out: &mut [(u32, f32)]) -> usize {
                let k = k.min(out.len());
                if k == 0 {
                    return 0;
                }
                let mut best: Vec<(f32, u32)> = Vec::with_capacity(k);
                let (chunks, rest) = scores.as_chunks::<8>();
                let mut idx = 0usize;
                for chunk in chunks {
                    if best.len() == k {
                        let mut keep = true;
                        if let Some(&(worst, _)) = best.last() {
                            let vw = _mm256_set1_ps(worst);
                            // SAFETY: `chunk` is `[f32; 8]`; one unaligned 32-byte load.
                            let v = unsafe { _mm256_loadu_ps(chunk.as_ptr()) };
                            let mask = _mm256_movemask_ps(_mm256_cmp_ps(v, vw, _CMP_GT_OQ));
                            keep = mask != 0;
                        }
                        if !keep {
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
        }
    };
}

kernel_impl! {
    /// SSE4.1 top-k: 4-lane threshold test against the current worst score.
    pub mod sse41 ["sse4.1" => Sse41]
        (scores: &[f32], k: usize, out: &mut [(u32, f32)]) -> usize {
        let k = k.min(out.len());
        if k == 0 {
            return 0;
        }
        let mut best: Vec<(f32, u32)> = Vec::with_capacity(k);
        let (chunks, rest) = scores.as_chunks::<4>();
        let mut idx = 0usize;
        for chunk in chunks {
            if best.len() == k {
                let mut keep = true;
                if let Some(&(worst, _)) = best.last() {
                    let vw = _mm_set1_ps(worst);
                    // SAFETY: `chunk` is `[f32; 4]`; one unaligned 16-byte load.
                    let v = unsafe { _mm_loadu_ps(chunk.as_ptr()) };
                    keep = _mm_movemask_ps(_mm_cmpgt_ps(v, vw)) != 0;
                }
                if !keep {
                    idx += 4;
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
            idx += 4;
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
}

topk_avx_impl!(avx, ["avx" => Avx]);
topk_avx_impl!(avx2, ["avx2" => Avx2]);
topk_avx_impl!(avx2_fma, ["avx2" => Avx2, "fma" => Fma]);
