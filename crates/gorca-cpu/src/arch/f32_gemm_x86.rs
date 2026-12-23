// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-gemm-small` on x86-64: AVX2+FMA intrinsics (tier 3) and SSE4.1/AVX/AVX2 tier-2 bodies.
#![allow(unsafe_code)]
// Loads and stores are unaligned (`loadu`/`storeu`): no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::x86_64::{_mm256_fmadd_ps, _mm256_loadu_ps, _mm256_set1_ps, _mm256_storeu_ps};

use crate::defs::f32_gemm_small::{gemm_ok, gemm_small_body_wide};
use crate::kernel_impl;

kernel_impl! {
    /// Tier-2 SSE4.1 small GEMM.
    pub mod gemm_sse41 ["sse4.1" => Sse41]
        (a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) -> () {
        gemm_small_body_wide(a, b, c, m, n, k);
    }
}

kernel_impl! {
    /// Tier-2 AVX small GEMM.
    pub mod gemm_avx ["avx" => Avx]
        (a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) -> () {
        gemm_small_body_wide(a, b, c, m, n, k);
    }
}

kernel_impl! {
    /// Tier-2 AVX2 small GEMM without FMA.
    pub mod gemm_avx2 ["avx2" => Avx2]
        (a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) -> () {
        gemm_small_body_wide(a, b, c, m, n, k);
    }
}

kernel_impl! {
    /// Tier-3 AVX2+FMA small GEMM: 8 output columns per `ymm`, `p` ascending.
    pub mod gemm_avx2_fma ["avx2" => Avx2, "fma" => Fma]
        (a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) -> () {
        if !gemm_ok(a, b, c, m, n, k) {
            return;
        }
        for i in 0..m {
            let crow = &mut c[i * n..(i + 1) * n];
            for v in crow.iter_mut() {
                *v = 0.0;
            }
            let (cv, cr) = crow.as_chunks_mut::<8>();
            for p in 0..k {
                let aip = _mm256_set1_ps(a[i * k + p]);
                let brow = &b[p * n..(p + 1) * n];
                let (bv, br) = brow.as_chunks::<8>();
                for (c8, b8) in cv.iter_mut().zip(bv) {
                    // SAFETY: `c8` and `b8` are each `[f32; 8]`; one unaligned 32-byte load and
                    // store each.
                    unsafe {
                        let acc = _mm256_loadu_ps(c8.as_ptr());
                        let vb = _mm256_loadu_ps(b8.as_ptr());
                        _mm256_storeu_ps(c8.as_mut_ptr(), _mm256_fmadd_ps(aip, vb, acc));
                    }
                }
                for (cj, bj) in cr.iter_mut().zip(br.iter()) {
                    *cj += a[i * k + p] * *bj;
                }
            }
        }
    }
}
