// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-exp`, `f32-tanh`, `f32-sigmoid` slice kernels on x86-64: the shared tier-2 8-lane
//! bodies compiled for SSE4.1/AVX/AVX2/AVX2+FMA. No `unsafe` in the bodies themselves; the
//! module-level allow is the `kernel_impl!` trampoline (ADR-0027 CD-9).
#![allow(unsafe_code)]

use crate::defs::f32_elem::{exp_slice_body_wide, sigmoid_slice_body_wide, tanh_slice_body_wide};
use crate::kernel_impl;

kernel_impl! {
    /// Tier-2 SSE4.1 exp slice.
    pub mod exp_sse41 ["sse4.1" => Sse41] (v: &mut [f32]) -> () {
        exp_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX exp slice.
    pub mod exp_avx ["avx" => Avx] (v: &mut [f32]) -> () {
        exp_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX2 exp slice.
    pub mod exp_avx2 ["avx2" => Avx2] (v: &mut [f32]) -> () {
        exp_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX2+FMA exp slice.
    pub mod exp_avx2_fma ["avx2" => Avx2, "fma" => Fma] (v: &mut [f32]) -> () {
        exp_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 SSE4.1 tanh slice.
    pub mod tanh_sse41 ["sse4.1" => Sse41] (v: &mut [f32]) -> () {
        tanh_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX tanh slice.
    pub mod tanh_avx ["avx" => Avx] (v: &mut [f32]) -> () {
        tanh_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX2 tanh slice.
    pub mod tanh_avx2 ["avx2" => Avx2] (v: &mut [f32]) -> () {
        tanh_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX2+FMA tanh slice.
    pub mod tanh_avx2_fma ["avx2" => Avx2, "fma" => Fma] (v: &mut [f32]) -> () {
        tanh_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 SSE4.1 sigmoid slice.
    pub mod sigmoid_sse41 ["sse4.1" => Sse41] (v: &mut [f32]) -> () {
        sigmoid_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX sigmoid slice.
    pub mod sigmoid_avx ["avx" => Avx] (v: &mut [f32]) -> () {
        sigmoid_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX2 sigmoid slice.
    pub mod sigmoid_avx2 ["avx2" => Avx2] (v: &mut [f32]) -> () {
        sigmoid_slice_body_wide(v);
    }
}

kernel_impl! {
    /// Tier-2 AVX2+FMA sigmoid slice.
    pub mod sigmoid_avx2_fma ["avx2" => Avx2, "fma" => Fma] (v: &mut [f32]) -> () {
        sigmoid_slice_body_wide(v);
    }
}
