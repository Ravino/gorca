// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-axpy` on x86-64: AVX2+FMA intrinsics (tier 3) and SSE4.1/AVX/AVX2 tier-2 bodies.
#![allow(unsafe_code)]
// Loads and stores are unaligned (`loadu`/`storeu`): no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::x86_64::{_mm256_fmadd_ps, _mm256_loadu_ps, _mm256_set1_ps, _mm256_storeu_ps};

use crate::defs::f32_axpy::axpy_body_wide;
use crate::kernel_impl;

kernel_impl! {
    /// Tier-2 SSE4.1: elementwise body compiled with SSE4.1 enabled.
    pub mod sse41 ["sse4.1" => Sse41] (y: &mut [f32], a: f32, x: &[f32]) -> () {
        axpy_body_wide(y, a, x);
    }
}

kernel_impl! {
    /// Tier-2 AVX: 8-wide elementwise body.
    pub mod avx ["avx" => Avx] (y: &mut [f32], a: f32, x: &[f32]) -> () {
        axpy_body_wide(y, a, x);
    }
}

kernel_impl! {
    /// Tier-2 AVX2 without FMA.
    pub mod avx2 ["avx2" => Avx2] (y: &mut [f32], a: f32, x: &[f32]) -> () {
        axpy_body_wide(y, a, x);
    }
}

kernel_impl! {
    /// Tier-3 AVX2+FMA: `y = a*x + y` in place, 8 floats per step, fused multiply-add.
    pub mod avx2_fma ["avx2" => Avx2, "fma" => Fma] (y: &mut [f32], a: f32, x: &[f32]) -> () {
        let n = y.len().min(x.len());
        let (y, x) = (&mut y[..n], &x[..n]);
        let va = _mm256_set1_ps(a);
        let (yv, yr) = y.as_chunks_mut::<8>();
        let (xv, xr) = x.as_chunks::<8>();
        for (y8, x8) in yv.iter_mut().zip(xv) {
            // SAFETY: `y8` and `x8` are `[f32; 8]`, exactly one 32-byte unaligned load/store
            // each; `loadu`/`storeu` have no alignment requirement.
            unsafe {
                let vy = _mm256_loadu_ps(y8.as_ptr());
                let vx = _mm256_loadu_ps(x8.as_ptr());
                _mm256_storeu_ps(y8.as_mut_ptr(), _mm256_fmadd_ps(va, vx, vy));
            }
        }
        for (yi, xi) in yr.iter_mut().zip(xr) {
            *yi += a * *xi;
        }
    }
}
