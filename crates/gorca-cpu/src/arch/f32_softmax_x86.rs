// SPDX-License-Identifier: GPL-3.0-or-later
//! `f32-softmax-masked` on x86-64: AVX2 intrinsics (tier 3 for the AVX2/AVX2+FMA tiers) and
//! the shared tier-2 8-lane body for SSE4.1/AVX hosts (which lack AVX2 integer shifts).
#![allow(unsafe_code)]
// Loads and stores are unaligned (`loadu`/`storeu`): no alignment precondition.
#![allow(clippy::cast_ptr_alignment)]

use core::arch::x86_64::{
    _CMP_GE_OQ, _CMP_UNORD_Q, _mm256_add_epi32, _mm256_add_ps, _mm256_and_ps, _mm256_castsi256_ps,
    _mm256_cmp_ps, _mm256_cvtepi32_ps, _mm256_cvttps_epi32, _mm256_div_ps, _mm256_loadu_ps,
    _mm256_max_ps, _mm256_movemask_ps, _mm256_mul_ps, _mm256_or_ps, _mm256_set1_epi32,
    _mm256_set1_ps, _mm256_setzero_ps, _mm256_slli_epi32, _mm256_storeu_ps, _mm256_sub_ps,
};

use crate::defs::f32_elem::{E0, E1, E2, E3, E4, E5, E6, LN2_HI, LN2_LO, LOG2E, exp_lane};
use crate::defs::f32_softmax::{softmax_masked_body_wide, softmax_masked_portable};
use crate::kernel_impl;

/// `exp` of 8 finite lanes in the fast range, the same polynomial and operation order as the
/// deterministic scalar `exp_poly` (no FMA), so the results match the scalar bits.
macro_rules! exp_vec_avx2 {
    ($v:expr) => {{
        let v = $v;
        let t = _mm256_mul_ps(v, _mm256_set1_ps(LOG2E));
        let half = _mm256_or_ps(_mm256_and_ps(t, _mm256_set1_ps(-0.0)), _mm256_set1_ps(0.5));
        let ki = _mm256_cvttps_epi32(_mm256_add_ps(t, half));
        let k = _mm256_cvtepi32_ps(ki);
        let r = _mm256_sub_ps(
            _mm256_sub_ps(v, _mm256_mul_ps(k, _mm256_set1_ps(LN2_HI))),
            _mm256_mul_ps(k, _mm256_set1_ps(LN2_LO)),
        );
        let p = _mm256_add_ps(
            _mm256_mul_ps(
                _mm256_add_ps(
                    _mm256_mul_ps(
                        _mm256_add_ps(
                            _mm256_mul_ps(
                                _mm256_add_ps(
                                    _mm256_mul_ps(
                                        _mm256_add_ps(
                                            _mm256_mul_ps(
                                                _mm256_add_ps(
                                                    _mm256_mul_ps(_mm256_set1_ps(E6), r),
                                                    _mm256_set1_ps(E5),
                                                ),
                                                r,
                                            ),
                                            _mm256_set1_ps(E4),
                                        ),
                                        r,
                                    ),
                                    _mm256_set1_ps(E3),
                                ),
                                r,
                            ),
                            _mm256_set1_ps(E2),
                        ),
                        r,
                    ),
                    _mm256_set1_ps(E1),
                ),
                r,
            ),
            _mm256_set1_ps(E0),
        );
        let scale = _mm256_castsi256_ps(_mm256_slli_epi32(
            _mm256_add_epi32(ki, _mm256_set1_epi32(127)),
            23,
        ));
        _mm256_mul_ps(p, scale)
    }};
}

macro_rules! softmax_avx2_impl {
    ($name:ident, [$($lit:literal => $feat:ident),+ $(,)?]) => {
        kernel_impl! {
            /// AVX2 masked softmax: vector max, exp and divide over all-unmasked 8-lane chunks.
            pub mod $name [$($lit => $feat),+]
                (scores: &mut [f32], mask: &[bool]) -> () {
                let n = scores.len();
                if mask.len() < n {
                    return;
                }
                let (sc, sr) = scores.as_chunks::<8>();
                let (mc, mr) = mask[..n].as_chunks::<8>();
                let mut maxv = _mm256_set1_ps(f32::NEG_INFINITY);
                let mut max_s = f32::NEG_INFINITY;
                let mut any = false;
                let mut has_nan = false;
                for (c, m) in sc.iter().zip(mc) {
                    if m.iter().all(|k| *k) {
                        // SAFETY: `c` is `[f32; 8]`; one unaligned 32-byte load.
                        let v = unsafe { _mm256_loadu_ps(c.as_ptr()) };
                        let nan = _mm256_movemask_ps(_mm256_cmp_ps(v, v, _CMP_UNORD_Q));
                        if nan != 0 {
                            has_nan = true;
                        } else {
                            any = true;
                            maxv = _mm256_max_ps(maxv, v);
                        }
                    } else {
                        for j in 0..8 {
                            if m[j] {
                                any = true;
                                let s = c[j];
                                if s.is_nan() {
                                    has_nan = true;
                                } else if s > max_s {
                                    max_s = s;
                                }
                            }
                        }
                    }
                }
                for (s, k) in sr.iter().zip(mr.iter()) {
                    if *k {
                        any = true;
                        if s.is_nan() {
                            has_nan = true;
                        } else if *s > max_s {
                            max_s = *s;
                        }
                    }
                }
                let mut lanes = [0.0f32; 8];
                // SAFETY: `lanes` is 8 f32; one unaligned 32-byte store.
                unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), maxv) };
                for v in lanes {
                    if v > max_s {
                        max_s = v;
                    }
                }
                if has_nan || !any || !max_s.is_finite() {
                    softmax_masked_portable(scores, mask);
                    return;
                }
                let vmax = _mm256_set1_ps(max_s);
                let min_arg = _mm256_set1_ps(-87.0);
                let mut vsum = _mm256_setzero_ps();
                let mut sum_s = 0.0f32;
                let (sc, sr) = scores.as_chunks_mut::<8>();
                let (mc, mr) = mask[..n].as_chunks::<8>();
                for (c, m) in sc.iter_mut().zip(mc) {
                    if m.iter().all(|k| *k) {
                        // SAFETY: `c` is `[f32; 8]`; one unaligned 32-byte load/store.
                        unsafe {
                            let v = _mm256_loadu_ps(c.as_ptr());
                            let arg = _mm256_sub_ps(v, vmax);
                            let ge = _mm256_movemask_ps(_mm256_cmp_ps(arg, min_arg, _CMP_GE_OQ));
                            let e = if ge == 0xFF {
                                exp_vec_avx2!(arg)
                            } else {
                                let mut a = [0.0f32; 8];
                                _mm256_storeu_ps(a.as_mut_ptr(), arg);
                                for x in &mut a {
                                    *x = exp_lane(*x);
                                }
                                _mm256_loadu_ps(a.as_ptr())
                            };
                            _mm256_storeu_ps(c.as_mut_ptr(), e);
                            vsum = _mm256_add_ps(vsum, e);
                        }
                    } else if m.iter().all(|k| !*k) {
                        for x in c.iter_mut() {
                            *x = 0.0;
                        }
                    } else {
                        for j in 0..8 {
                            if m[j] {
                                let e = exp_lane(c[j] - max_s);
                                c[j] = e;
                                sum_s += e;
                            } else {
                                c[j] = 0.0;
                            }
                        }
                    }
                }
                for (s, k) in sr.iter_mut().zip(mr.iter()) {
                    if *k {
                        let e = exp_lane(*s - max_s);
                        *s = e;
                        sum_s += e;
                    } else {
                        *s = 0.0;
                    }
                }
                let mut sum_lanes = [0.0f32; 8];
                // SAFETY: `sum_lanes` is 8 f32; one unaligned 32-byte store.
                unsafe { _mm256_storeu_ps(sum_lanes.as_mut_ptr(), vsum) };
                let mut sum = 0.0f32;
                for v in sum_lanes {
                    sum += v;
                }
                sum += sum_s;
                let vsum_b = _mm256_set1_ps(sum);
                let (sc, sr) = scores.as_chunks_mut::<8>();
                let (mc, mr) = mask[..n].as_chunks::<8>();
                for (c, m) in sc.iter_mut().zip(mc) {
                    if m.iter().all(|k| *k) {
                        // SAFETY: `c` is `[f32; 8]`; one unaligned 32-byte load/store.
                        unsafe {
                            let e = _mm256_loadu_ps(c.as_ptr());
                            _mm256_storeu_ps(c.as_mut_ptr(), _mm256_div_ps(e, vsum_b));
                        }
                    } else if !m.iter().all(|k| !*k) {
                        for j in 0..8 {
                            if m[j] {
                                c[j] /= sum;
                            } else {
                                c[j] = 0.0;
                            }
                        }
                    }
                }
                for (s, k) in sr.iter_mut().zip(mr.iter()) {
                    if *k {
                        *s /= sum;
                    }
                }
            }
        }
    };
}

softmax_avx2_impl!(avx2, ["avx2" => Avx2]);
softmax_avx2_impl!(avx2_fma, ["avx2" => Avx2, "fma" => Fma]);

kernel_impl! {
    /// Tier-2 SSE4.1 masked softmax (shared 8-lane body).
    pub mod sse41 ["sse4.1" => Sse41] (scores: &mut [f32], mask: &[bool]) -> () {
        softmax_masked_body_wide(scores, mask);
    }
}

kernel_impl! {
    /// Tier-2 AVX masked softmax (shared 8-lane body).
    pub mod avx ["avx" => Avx] (scores: &mut [f32], mask: &[bool]) -> () {
        softmax_masked_body_wide(scores, mask);
    }
}
