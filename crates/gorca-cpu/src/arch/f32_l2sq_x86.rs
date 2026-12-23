// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-l2sq` on x86-64: the shared tier-2 4-lane `f64` body compiled for
//! SSE4.1/AVX/AVX2/AVX2+FMA.
#![allow(unsafe_code)]

use crate::defs::f32_l2sq::l2sq_body_wide;
use crate::kernel_impl;

kernel_impl! {
    /// Tier-2 SSE4.1 squared L2 norm.
    pub mod sse41 ["sse4.1" => Sse41] (v: &[f32]) -> f64 {
        l2sq_body_wide(v)
    }
}

kernel_impl! {
    /// Tier-2 AVX squared L2 norm.
    pub mod avx ["avx" => Avx] (v: &[f32]) -> f64 {
        l2sq_body_wide(v)
    }
}

kernel_impl! {
    /// Tier-2 AVX2 squared L2 norm.
    pub mod avx2 ["avx2" => Avx2] (v: &[f32]) -> f64 {
        l2sq_body_wide(v)
    }
}

kernel_impl! {
    /// Tier-2 AVX2+FMA squared L2 norm.
    pub mod avx2_fma ["avx2" => Avx2, "fma" => Fma] (v: &[f32]) -> f64 {
        l2sq_body_wide(v)
    }
}
