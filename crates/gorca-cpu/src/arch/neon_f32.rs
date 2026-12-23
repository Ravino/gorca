// SPDX-License-Identifier: GPL-3.0-or-later
//! aarch64 NEON (`neon_f32`) f32 kernels. NEON/ASIMD is part of the aarch64 baseline
//! (ADR-0027 section 2.4, ADR-0038 section 2.4): the implementations require `Neon`, which is
//! always detected on aarch64, so they are selected without a Cap or a log line.
//!
//! The vector kernels use `core::arch::aarch64` intrinsics; the remaining kernels use the
//! shared tier-2 safe bodies compiled with NEON (the aarch64 baseline).
#![allow(unsafe_code)]
// Loads and stores use `vld1q_f32`/`vst1q_f32`: no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::aarch64::{vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32, vst1q_f32};

use crate::defs::f32_elem::{exp_slice_body_wide, sigmoid_slice_body_wide, tanh_slice_body_wide};
use crate::defs::f32_gemm_small::gemm_small_body_wide;
use crate::defs::f32_l2sq::l2sq_body_wide;
use crate::defs::f32_matvec::{matvec_ok, matvec_t_ok};
use crate::defs::f32_softmax::softmax_masked_body_wide;
use crate::defs::f32_topk::topk_body_wide;
use crate::kernel_impl;

kernel_impl! {
    /// NEON dot product: two `float32x4_t` accumulators, 8 floats per step.
    pub mod dot_neon ["neon" => Neon] (a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (a, b) = (&a[..n], &b[..n]);
        let (av, ar) = a.as_chunks::<4>();
        let (bv, br) = b.as_chunks::<4>();
        let m = av.len().min(bv.len());
        let mut acc0 = vdupq_n_f32(0.0);
        let mut acc1 = vdupq_n_f32(0.0);
        let mut i = 0usize;
        while i + 2 <= m {
            // SAFETY: `i..i+2` are in range; each chunk is `[f32; 4]`, one 16-byte load each;
            // `vld1q_f32` has no alignment requirement.
            unsafe {
                acc0 = vfmaq_f32(
                    acc0,
                    vld1q_f32(av[i].as_ptr()),
                    vld1q_f32(bv[i].as_ptr()),
                );
                acc1 = vfmaq_f32(
                    acc1,
                    vld1q_f32(av[i + 1].as_ptr()),
                    vld1q_f32(bv[i + 1].as_ptr()),
                );
            }
            i += 2;
        }
        while i < m {
            // SAFETY: as above for one chunk.
            unsafe {
                acc0 = vfmaq_f32(acc0, vld1q_f32(av[i].as_ptr()), vld1q_f32(bv[i].as_ptr()));
            }
            i += 1;
        }
        let mut sum = vaddvq_f32(vaddq_f32(acc0, acc1));
        for (x, y) in ar.iter().zip(br) {
            sum += x * y;
        }
        sum
    }
}

kernel_impl! {
    /// NEON axpy: `y += a*x`, 4 floats per step, fused multiply-add.
    pub mod axpy_neon ["neon" => Neon] (y: &mut [f32], a: f32, x: &[f32]) -> () {
        let n = y.len().min(x.len());
        let (y, x) = (&mut y[..n], &x[..n]);
        let va = vdupq_n_f32(a);
        let (yv, yr) = y.as_chunks_mut::<4>();
        let (xv, xr) = x.as_chunks::<4>();
        for (y4, x4) in yv.iter_mut().zip(xv) {
            // SAFETY: `y4` and `x4` are `[f32; 4]`; one 16-byte load/store each.
            unsafe {
                let vy = vld1q_f32(y4.as_ptr());
                let vx = vld1q_f32(x4.as_ptr());
                vst1q_f32(y4.as_mut_ptr(), vfmaq_f32(vy, va, vx));
            }
        }
        for (yi, xi) in yr.iter_mut().zip(xr) {
            *yi += a * *xi;
        }
    }
}

/// One NEON row dot product; `row` and `x` are the row and vector (length at least `n`).
#[allow(clippy::inline_always)]
#[inline(always)]
fn row_dot_neon(row: &[f32], x: &[f32], n: usize) -> f32 {
    let (rv, rr) = row[..n].as_chunks::<4>();
    let (xv, xr) = x[..n].as_chunks::<4>();
    let mut acc = vdupq_n_f32(0.0);
    for (r4, x4) in rv.iter().zip(xv) {
        // SAFETY: each chunk is `[f32; 4]`; one 16-byte load each.
        unsafe {
            acc = vfmaq_f32(acc, vld1q_f32(r4.as_ptr()), vld1q_f32(x4.as_ptr()));
        }
    }
    let mut sum = vaddvq_f32(acc);
    for (r, xv) in rr.iter().zip(xr) {
        sum += r * xv;
    }
    sum
}

kernel_impl! {
    /// NEON matvec: one NEON dot product per row.
    pub mod matvec_neon ["neon" => Neon]
        (a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) -> () {
        if !matvec_ok(a, x, y, m, n) {
            return;
        }
        for i in 0..m {
            y[i] = row_dot_neon(&a[i * n..(i + 1) * n], x, n);
        }
    }
}

kernel_impl! {
    /// NEON transposed matvec: 4 output columns per `float32x4_t`, rows in ascending order.
    pub mod matvec_t_neon ["neon" => Neon]
        (a: &[f32], y: &[f32], x: &mut [f32], m: usize, n: usize) -> () {
        if !matvec_t_ok(a, y, x, m, n) {
            return;
        }
        let (xv, xr) = x[..n].as_chunks_mut::<4>();
        let cols = xv.len() * 4;
        for (ci, out4) in xv.iter_mut().enumerate() {
            let col = ci * 4;
            let mut acc = vdupq_n_f32(0.0);
            for i in 0..m {
                let row = &a[i * n + col..i * n + col + 4];
                let yi = vdupq_n_f32(y[i]);
                // SAFETY: `row` is exactly 4 f32 (`matvec_t_ok` gives `n >= col + 4` and
                // `a.len() >= m*n`); one 16-byte load.
                unsafe {
                    acc = vfmaq_f32(acc, vld1q_f32(row.as_ptr()), yi);
                }
            }
            // SAFETY: `out4` is `[f32; 4]`; one 16-byte store.
            unsafe { vst1q_f32(out4.as_mut_ptr(), acc) };
        }
        for (k, out) in xr.iter_mut().enumerate() {
            let j = cols + k;
            let mut sum = 0.0f32;
            for i in 0..m {
                sum += a[i * n + j] * y[i];
            }
            *out = sum;
        }
    }
}

// The remaining kernels use the shared tier-2 bodies; aarch64 builds have NEON baseline, so
// LLVM vectorises their 8-lane loops with NEON instructions.
kernel_impl! {
    /// NEON small GEMM (tier-2 shared body).
    pub mod gemm_small_neon ["neon" => Neon]
        (a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) -> () {
        gemm_small_body_wide(a, b, c, m, n, k);
    }
}

kernel_impl! {
    /// NEON exp slice (tier-2 shared body).
    pub mod exp_neon ["neon" => Neon] (v: &mut [f32]) -> () {
        exp_slice_body_wide(v);
    }
}

kernel_impl! {
    /// NEON tanh slice (tier-2 shared body).
    pub mod tanh_neon ["neon" => Neon] (v: &mut [f32]) -> () {
        tanh_slice_body_wide(v);
    }
}

kernel_impl! {
    /// NEON sigmoid slice (tier-2 shared body).
    pub mod sigmoid_neon ["neon" => Neon] (v: &mut [f32]) -> () {
        sigmoid_slice_body_wide(v);
    }
}

kernel_impl! {
    /// NEON masked softmax (tier-2 shared body).
    pub mod softmax_neon ["neon" => Neon] (scores: &mut [f32], mask: &[bool]) -> () {
        softmax_masked_body_wide(scores, mask);
    }
}

kernel_impl! {
    /// NEON top-k (tier-2 shared body).
    pub mod topk_neon ["neon" => Neon] (scores: &[f32], k: usize, out: &mut [(u32, f32)]) -> usize {
        topk_body_wide(scores, k, out)
    }
}

kernel_impl! {
    /// NEON squared L2 norm (tier-2 shared body).
    pub mod l2sq_neon ["neon" => Neon] (v: &[f32]) -> f64 {
        l2sq_body_wide(v)
    }
}
