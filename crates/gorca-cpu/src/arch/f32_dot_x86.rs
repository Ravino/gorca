// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-dot-fast` on x86-64: AVX2+FMA intrinsics (tier 3), and SSE4.1/AVX/AVX2 tier-2
//! multiversioned plain Rust (`dot_body_wide` compiled with each feature set).
#![allow(unsafe_code)]
// Loads and stores are unaligned (`loadu`/`storeu`): no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::x86_64::{
    _mm256_add_ps, _mm256_fmadd_ps, _mm256_loadu_ps, _mm256_setzero_ps, _mm256_storeu_ps,
};

use crate::defs::f32_dot::dot_body_wide;
use crate::kernel_impl;

kernel_impl! {
    /// Tier-2 SSE4.1: the shared 8-lane body compiled with SSE4.1 enabled.
    pub mod sse41 ["sse4.1" => Sse41] (a: &[f32], b: &[f32]) -> f32 {
        dot_body_wide(a, b)
    }
}

kernel_impl! {
    /// Tier-2 AVX: 8-wide `ymm` vectorisation of the shared body.
    pub mod avx ["avx" => Avx] (a: &[f32], b: &[f32]) -> f32 {
        dot_body_wide(a, b)
    }
}

kernel_impl! {
    /// Tier-2 AVX2 without FMA: same 8-wide body, selects when FMA is absent.
    pub mod avx2 ["avx2" => Avx2] (a: &[f32], b: &[f32]) -> f32 {
        dot_body_wide(a, b)
    }
}

kernel_impl! {
    /// Tier-3 AVX2+FMA: four independent `ymm` accumulators, 32 floats per step.
    pub mod avx2_fma ["avx2" => Avx2, "fma" => Fma] (a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (a, b) = (&a[..n], &b[..n]);
        let (av, ar) = a.as_chunks::<8>();
        let (bv, br) = b.as_chunks::<8>();
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut acc2 = _mm256_setzero_ps();
        let mut acc3 = _mm256_setzero_ps();
        let m = av.len().min(bv.len());
        let mut i = 0usize;
        while i + 4 <= m {
            // SAFETY: `i..i+4` are in range of both chunk arrays; each element is `[f32; 8]`,
            // so the 32-byte loads read exactly 8 floats inside the slice; `loadu` has no
            // alignment requirement.
            unsafe {
                acc0 = _mm256_fmadd_ps(
                    _mm256_loadu_ps(av[i].as_ptr()),
                    _mm256_loadu_ps(bv[i].as_ptr()),
                    acc0,
                );
                acc1 = _mm256_fmadd_ps(
                    _mm256_loadu_ps(av[i + 1].as_ptr()),
                    _mm256_loadu_ps(bv[i + 1].as_ptr()),
                    acc1,
                );
                acc2 = _mm256_fmadd_ps(
                    _mm256_loadu_ps(av[i + 2].as_ptr()),
                    _mm256_loadu_ps(bv[i + 2].as_ptr()),
                    acc2,
                );
                acc3 = _mm256_fmadd_ps(
                    _mm256_loadu_ps(av[i + 3].as_ptr()),
                    _mm256_loadu_ps(bv[i + 3].as_ptr()),
                    acc3,
                );
            }
            i += 4;
        }
        while i < m {
            // SAFETY: `i < m <= av.len(), bv.len()`; each chunk is `[f32; 8]`.
            unsafe {
                acc0 = _mm256_fmadd_ps(
                    _mm256_loadu_ps(av[i].as_ptr()),
                    _mm256_loadu_ps(bv[i].as_ptr()),
                    acc0,
                );
            }
            i += 1;
        }
        let total = _mm256_add_ps(_mm256_add_ps(acc0, acc1), _mm256_add_ps(acc2, acc3));
        let mut lanes = [0.0f32; 8];
        // SAFETY: `lanes` holds 8 f32; `storeu` writes exactly one ymm without alignment
        // requirements.
        unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), total) };
        let mut sum = 0.0f32;
        for v in lanes {
            sum += v;
        }
        for (x, y) in ar.iter().zip(br) {
            sum += x * y;
        }
        sum
    }
}
