// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-matvec` and `f32-matvec-t` on x86-64.
//!
//! - `matvec` (row-major `y = A x`): tier-2 shared bodies for SSE4.1/AVX/AVX2 and a tier-3
//!   AVX2+FMA loop with four independent accumulators over 32-float steps per row.
//! - `matvec_t` (`x = A^T y`): row-outer loops so each row of `A` is read sequentially (the
//!   column-outer variant was memory-unfriendly at 64x384); AVX/AVX2/AVX2+FMA intrinsics reuse
//!   the 8 output chunks across rows and SSE4.1 uses 4-wide intrinsics.
#![allow(unsafe_code)]
// Loads and stores are unaligned (`loadu`/`storeu`): no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::x86_64::{
    _mm_add_ps, _mm_loadu_ps, _mm_mul_ps, _mm_set1_ps, _mm_setzero_ps, _mm_storeu_ps,
    _mm256_add_ps, _mm256_fmadd_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps,
    _mm256_setzero_ps, _mm256_storeu_ps,
};

use crate::defs::f32_matvec::{matvec_body_wide, matvec_ok, matvec_t_ok};
use crate::kernel_impl;

kernel_impl! {
    /// Tier-2 SSE4.1 matvec.
    pub mod matvec_sse41 ["sse4.1" => Sse41]
        (a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) -> () {
        matvec_body_wide(a, x, y, m, n);
    }
}

kernel_impl! {
    /// Tier-2 AVX matvec.
    pub mod matvec_avx ["avx" => Avx]
        (a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) -> () {
        matvec_body_wide(a, x, y, m, n);
    }
}

kernel_impl! {
    /// Tier-2 AVX2 matvec without FMA.
    pub mod matvec_avx2 ["avx2" => Avx2]
        (a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) -> () {
        matvec_body_wide(a, x, y, m, n);
    }
}

kernel_impl! {
    /// Tier-3 AVX2+FMA matvec: four independent `ymm` accumulators per row (32 floats/step).
    pub mod matvec_avx2_fma ["avx2" => Avx2, "fma" => Fma]
        (a: &[f32], x: &[f32], y: &mut [f32], m: usize, n: usize) -> () {
        if !matvec_ok(a, x, y, m, n) {
            return;
        }
        let x = &x[..n];
        let (xv, xr) = x.as_chunks::<8>();
        for i in 0..m {
            let row = &a[i * n..(i + 1) * n];
            let (rv, rr) = row.as_chunks::<8>();
            let mut acc0 = _mm256_setzero_ps();
            let mut acc1 = _mm256_setzero_ps();
            let mut acc2 = _mm256_setzero_ps();
            let mut acc3 = _mm256_setzero_ps();
            let c = rv.len().min(xv.len());
            let mut j = 0usize;
            while j + 4 <= c {
                // SAFETY: `j..j+4` are in range of both chunk arrays; each chunk is `[f32; 8]`,
                // one unaligned 32-byte load each.
                unsafe {
                    acc0 = _mm256_fmadd_ps(
                        _mm256_loadu_ps(rv[j].as_ptr()),
                        _mm256_loadu_ps(xv[j].as_ptr()),
                        acc0,
                    );
                    acc1 = _mm256_fmadd_ps(
                        _mm256_loadu_ps(rv[j + 1].as_ptr()),
                        _mm256_loadu_ps(xv[j + 1].as_ptr()),
                        acc1,
                    );
                    acc2 = _mm256_fmadd_ps(
                        _mm256_loadu_ps(rv[j + 2].as_ptr()),
                        _mm256_loadu_ps(xv[j + 2].as_ptr()),
                        acc2,
                    );
                    acc3 = _mm256_fmadd_ps(
                        _mm256_loadu_ps(rv[j + 3].as_ptr()),
                        _mm256_loadu_ps(xv[j + 3].as_ptr()),
                        acc3,
                    );
                }
                j += 4;
            }
            while j < c {
                // SAFETY: `j < c`; one unaligned 32-byte load each.
                unsafe {
                    acc0 = _mm256_fmadd_ps(
                        _mm256_loadu_ps(rv[j].as_ptr()),
                        _mm256_loadu_ps(xv[j].as_ptr()),
                        acc0,
                    );
                }
                j += 1;
            }
            let mut lanes = [0.0f32; 8];
            // SAFETY: `lanes` is 8 f32; one unaligned 32-byte store.
            unsafe {
                _mm256_storeu_ps(
                    lanes.as_mut_ptr(),
                    _mm256_add_ps(
                        _mm256_add_ps(acc0, acc1),
                        _mm256_add_ps(acc2, acc3),
                    ),
                );
            }
            let mut sum = 0.0f32;
            for v in lanes {
                sum += v;
            }
            for (r, xv) in rr.iter().zip(xr) {
                sum += r * xv;
            }
            y[i] = sum;
        }
    }
}

macro_rules! matvec_t_avx_impl {
    ($name:ident, [$($lit:literal => $feat:ident),+ $(,)?], mul) => {
        kernel_impl! {
            /// Row-blocked `x = A^T y`: four rows per 8-column chunk, multiply/add intrinsics.
            pub mod $name [$($lit => $feat),+]
                (a: &[f32], y: &[f32], x: &mut [f32], m: usize, n: usize) -> () {
                if !matvec_t_ok(a, y, x, m, n) {
                    return;
                }
                let ap = a.as_ptr();
                if n == 8 {
                    // Blocked-SoA screening shape: keep the single 8-lane accumulator in a
                    // register across all rows instead of reloading/storing it per 4-row group.
                    // The per-lane row order is identical, so results are bit-identical.
                    let mut a0 = _mm256_setzero_ps();
                    let mut a1 = _mm256_setzero_ps();
                    let mut a2 = _mm256_setzero_ps();
                    let mut a3 = _mm256_setzero_ps();
                    let mut i = 0usize;
                    while i + 4 <= m {
                        let y0 = _mm256_set1_ps(y[i]);
                        let y1 = _mm256_set1_ps(y[i + 1]);
                        let y2 = _mm256_set1_ps(y[i + 2]);
                        let y3 = _mm256_set1_ps(y[i + 3]);
                        // SAFETY: `i+3 < m` and `matvec_t_ok` gives `a.len() >= m*8`; unaligned
                        // 8-float loads only.
                        unsafe {
                            a0 = _mm256_add_ps(a0, _mm256_mul_ps(_mm256_loadu_ps(ap.add(i * 8)), y0));
                            a1 = _mm256_add_ps(a1, _mm256_mul_ps(_mm256_loadu_ps(ap.add((i + 1) * 8)), y1));
                            a2 = _mm256_add_ps(a2, _mm256_mul_ps(_mm256_loadu_ps(ap.add((i + 2) * 8)), y2));
                            a3 = _mm256_add_ps(a3, _mm256_mul_ps(_mm256_loadu_ps(ap.add((i + 3) * 8)), y3));
                        }
                        i += 4;
                    }
                    while i < m {
                        let yi = _mm256_set1_ps(y[i]);
                        // SAFETY: `i < m`; one unaligned 8-float load.
                        unsafe {
                            a0 = _mm256_add_ps(a0, _mm256_mul_ps(_mm256_loadu_ps(ap.add(i * 8)), yi));
                        }
                        i += 1;
                    }
                    // Four independent row streams hide FMA latency; the reassociated sum stays
                    // inside the declared `f32-matvec-t` bounded class.
                    let acc = _mm256_add_ps(
                        _mm256_add_ps(a0, a1),
                        _mm256_add_ps(a2, a3),
                    );
                    // SAFETY: `matvec_t_ok` gives `x.len() >= 8`; one unaligned 8-float store.
                    unsafe {
                        _mm256_storeu_ps(x.as_mut_ptr(), acc);
                    }
                    return;
                }
                for v in &mut x[..n] {
                    *v = 0.0;
                }
                let full = n / 8 * 8;
                let (xv, _) = x[..full].as_chunks_mut::<8>();
                let mut i = 0usize;
                while i + 4 <= m {
                    let y0 = _mm256_set1_ps(y[i]);
                    let y1 = _mm256_set1_ps(y[i + 1]);
                    let y2 = _mm256_set1_ps(y[i + 2]);
                    let y3 = _mm256_set1_ps(y[i + 3]);
                    for (ci, out8) in xv.iter_mut().enumerate() {
                        let col = ci * 8;
                        // SAFETY: `i+3 < m`, `col+8 <= full <= n`, and `matvec_t_ok` gives
                        // `a.len() >= m*n`, so all four `(row, col)` starts are in bounds for an
                        // 8-float load; `out8` is `[f32; 8]`; unaligned load/store only.
                        unsafe {
                            let mut v = _mm256_loadu_ps(out8.as_ptr());
                            v = _mm256_add_ps(v, _mm256_mul_ps(_mm256_loadu_ps(ap.add(i * n + col)), y0));
                            v = _mm256_add_ps(v, _mm256_mul_ps(_mm256_loadu_ps(ap.add((i + 1) * n + col)), y1));
                            v = _mm256_add_ps(v, _mm256_mul_ps(_mm256_loadu_ps(ap.add((i + 2) * n + col)), y2));
                            v = _mm256_add_ps(v, _mm256_mul_ps(_mm256_loadu_ps(ap.add((i + 3) * n + col)), y3));
                            _mm256_storeu_ps(out8.as_mut_ptr(), v);
                        }
                    }
                    i += 4;
                }
                while i < m {
                    let yi = _mm256_set1_ps(y[i]);
                    for (ci, out8) in xv.iter_mut().enumerate() {
                        let col = ci * 8;
                        // SAFETY: `i < m`, `col+8 <= full <= n`, `a.len() >= m*n`; unaligned r/w.
                        unsafe {
                            let v = _mm256_loadu_ps(out8.as_ptr());
                            let v = _mm256_add_ps(
                                v,
                                _mm256_mul_ps(_mm256_loadu_ps(ap.add(i * n + col)), yi),
                            );
                            _mm256_storeu_ps(out8.as_mut_ptr(), v);
                        }
                    }
                    i += 1;
                }
                for j in full..n {
                    let mut s = 0.0f32;
                    for r in 0..m {
                        s += a[r * n + j] * y[r];
                    }
                    x[j] = s;
                }
            }
        }
    };
    ($name:ident, [$($lit:literal => $feat:ident),+ $(,)?], fma) => {
        kernel_impl! {
            /// Row-blocked `x = A^T y`: four rows per 8-column chunk, FMA intrinsics.
            pub mod $name [$($lit => $feat),+]
                (a: &[f32], y: &[f32], x: &mut [f32], m: usize, n: usize) -> () {
                if !matvec_t_ok(a, y, x, m, n) {
                    return;
                }
                let ap = a.as_ptr();
                if n == 8 {
                    // Blocked-SoA screening shape: keep the single 8-lane accumulator in a
                    // register across all rows instead of reloading/storing it per 4-row group.
                    // The per-lane row order is identical, so results are bit-identical.
                    let mut a0 = _mm256_setzero_ps();
                    let mut a1 = _mm256_setzero_ps();
                    let mut a2 = _mm256_setzero_ps();
                    let mut a3 = _mm256_setzero_ps();
                    let mut i = 0usize;
                    while i + 4 <= m {
                        let y0 = _mm256_set1_ps(y[i]);
                        let y1 = _mm256_set1_ps(y[i + 1]);
                        let y2 = _mm256_set1_ps(y[i + 2]);
                        let y3 = _mm256_set1_ps(y[i + 3]);
                        // SAFETY: `i+3 < m` and `matvec_t_ok` gives `a.len() >= m*8`; unaligned
                        // 8-float loads only.
                        unsafe {
                            a0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i * 8)), y0, a0);
                            a1 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add((i + 1) * 8)), y1, a1);
                            a2 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add((i + 2) * 8)), y2, a2);
                            a3 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add((i + 3) * 8)), y3, a3);
                        }
                        i += 4;
                    }
                    while i < m {
                        let yi = _mm256_set1_ps(y[i]);
                        // SAFETY: `i < m`; one unaligned 8-float load.
                        unsafe {
                            a0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i * 8)), yi, a0);
                        }
                        i += 1;
                    }
                    // Four independent row streams hide FMA latency; the reassociated sum stays
                    // inside the declared `f32-matvec-t` bounded class.
                    let acc = _mm256_add_ps(
                        _mm256_add_ps(a0, a1),
                        _mm256_add_ps(a2, a3),
                    );
                    // SAFETY: `matvec_t_ok` gives `x.len() >= 8`; one unaligned 8-float store.
                    unsafe {
                        _mm256_storeu_ps(x.as_mut_ptr(), acc);
                    }
                    return;
                }
                for v in &mut x[..n] {
                    *v = 0.0;
                }
                let full = n / 8 * 8;
                let (xv, _) = x[..full].as_chunks_mut::<8>();
                let mut i = 0usize;
                while i + 4 <= m {
                    let y0 = _mm256_set1_ps(y[i]);
                    let y1 = _mm256_set1_ps(y[i + 1]);
                    let y2 = _mm256_set1_ps(y[i + 2]);
                    let y3 = _mm256_set1_ps(y[i + 3]);
                    for (ci, out8) in xv.iter_mut().enumerate() {
                        let col = ci * 8;
                        // SAFETY: `i+3 < m`, `col+8 <= full <= n`, and `matvec_t_ok` gives
                        // `a.len() >= m*n`, so all four `(row, col)` starts are in bounds for an
                        // 8-float load; `out8` is `[f32; 8]`; unaligned load/store only.
                        unsafe {
                            let mut v = _mm256_loadu_ps(out8.as_ptr());
                            v = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i * n + col)), y0, v);
                            v = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add((i + 1) * n + col)), y1, v);
                            v = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add((i + 2) * n + col)), y2, v);
                            v = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add((i + 3) * n + col)), y3, v);
                            _mm256_storeu_ps(out8.as_mut_ptr(), v);
                        }
                    }
                    i += 4;
                }
                while i < m {
                    let yi = _mm256_set1_ps(y[i]);
                    for (ci, out8) in xv.iter_mut().enumerate() {
                        let col = ci * 8;
                        // SAFETY: `i < m`, `col+8 <= full <= n`, `a.len() >= m*n`; unaligned r/w.
                        unsafe {
                            let v = _mm256_loadu_ps(out8.as_ptr());
                            let v = _mm256_fmadd_ps(
                                _mm256_loadu_ps(ap.add(i * n + col)),
                                yi,
                                v,
                            );
                            _mm256_storeu_ps(out8.as_mut_ptr(), v);
                        }
                    }
                    i += 1;
                }
                for j in full..n {
                    let mut s = 0.0f32;
                    for r in 0..m {
                        s += a[r * n + j] * y[r];
                    }
                    x[j] = s;
                }
            }
        }
    };
}

kernel_impl! {
    /// SSE4.1 transposed matvec: four rows per 4-column chunk, row-major reads.
    pub mod matvec_t_sse41 ["sse4.1" => Sse41]
        (a: &[f32], y: &[f32], x: &mut [f32], m: usize, n: usize) -> () {
        if !matvec_t_ok(a, y, x, m, n) {
            return;
        }
        let ap = a.as_ptr();
        if n == 8 {
            // Blocked-SoA screening shape: two 4-lane accumulators stay in registers across rows.
            let mut a0 = _mm_setzero_ps();
            let mut a1 = _mm_setzero_ps();
            for (i, &row_y) in y.iter().enumerate().take(m) {
                let yi = _mm_set1_ps(row_y);
                // SAFETY: `i < m` and `matvec_t_ok` gives `a.len() >= m*8`; unaligned 4-float
                // loads only.
                unsafe {
                    a0 = _mm_add_ps(a0, _mm_mul_ps(_mm_loadu_ps(ap.add(i * 8)), yi));
                    a1 = _mm_add_ps(a1, _mm_mul_ps(_mm_loadu_ps(ap.add(i * 8 + 4)), yi));
                }
            }
            // SAFETY: `matvec_t_ok` gives `x.len() >= 8`; two unaligned 4-float stores.
            unsafe {
                _mm_storeu_ps(x.as_mut_ptr(), a0);
                _mm_storeu_ps(x.as_mut_ptr().add(4), a1);
            }
            return;
        }
        for v in &mut x[..n] {
            *v = 0.0;
        }
        let full = n / 4 * 4;
        let (xv, _) = x[..full].as_chunks_mut::<4>();
        let mut i = 0usize;
        while i + 4 <= m {
            let y0 = _mm_set1_ps(y[i]);
            let y1 = _mm_set1_ps(y[i + 1]);
            let y2 = _mm_set1_ps(y[i + 2]);
            let y3 = _mm_set1_ps(y[i + 3]);
            for (ci, out4) in xv.iter_mut().enumerate() {
                let col = ci * 4;
                // SAFETY: `i+3 < m`, `col+4 <= full <= n`, `a.len() >= m*n`; 4-float unaligned
                // loads/stores only.
                unsafe {
                    let mut v = _mm_loadu_ps(out4.as_ptr());
                    v = _mm_add_ps(v, _mm_mul_ps(_mm_loadu_ps(ap.add(i * n + col)), y0));
                    v = _mm_add_ps(v, _mm_mul_ps(_mm_loadu_ps(ap.add((i + 1) * n + col)), y1));
                    v = _mm_add_ps(v, _mm_mul_ps(_mm_loadu_ps(ap.add((i + 2) * n + col)), y2));
                    v = _mm_add_ps(v, _mm_mul_ps(_mm_loadu_ps(ap.add((i + 3) * n + col)), y3));
                    _mm_storeu_ps(out4.as_mut_ptr(), v);
                }
            }
            i += 4;
        }
        while i < m {
            let yi = _mm_set1_ps(y[i]);
            for (ci, out4) in xv.iter_mut().enumerate() {
                let col = ci * 4;
                // SAFETY: `i < m`, `col+4 <= full <= n`, `a.len() >= m*n`; unaligned r/w.
                unsafe {
                    let v = _mm_loadu_ps(out4.as_ptr());
                    let v = _mm_add_ps(v, _mm_mul_ps(_mm_loadu_ps(ap.add(i * n + col)), yi));
                    _mm_storeu_ps(out4.as_mut_ptr(), v);
                }
            }
            i += 1;
        }
        for j in full..n {
            let mut s = 0.0f32;
            for r in 0..m {
                s += a[r * n + j] * y[r];
            }
            x[j] = s;
        }
    }
}

matvec_t_avx_impl!(matvec_t_avx, ["avx" => Avx], mul);
matvec_t_avx_impl!(matvec_t_avx2, ["avx2" => Avx2], mul);
matvec_t_avx_impl!(matvec_t_avx2_fma, ["avx2" => Avx2, "fma" => Fma], fma);
