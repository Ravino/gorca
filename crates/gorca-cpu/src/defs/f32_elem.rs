// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic elementary functions: `exp`, `tanh`, `sigmoid` (ADR-0038 section 2.2, NC-4).
//!
//! The canonical specification is the portable polynomial/rational code in this module. It
//! uses no libm call, so the last bits do not depend on the host libc or CPU: a given input
//! produces the same `f32` bits on every supported host and under every `GORCA_CPU_DISABLE`
//! profile. Training and checkpoints use these canonical scalar functions (`elem::exp` and
//! friends); inference may use the dispatched slice kernels, which are `Bounded`.
//!
//! ## `exp(x)`
//!
//! Range reduction `x = k*ln2 + r` with `|r| <= ln(2)/2`, `k = round_half_away_from_zero(x /
//! ln2)`, the split constants `LN2_HI = 0.693145751953125` and `LN2_LO = 1.428606765330187e-6`
//! (both exact f32 values), and the degree-6 Taylor polynomial
//! `1 + r*(1 + r*(1/2 + r*(1/6 + r*(1/24 + r*(1/120 + r*(1/720))))))`
//! (published coefficients below). `2^k` is built from the exponent bits for `k in [-126, 127]`
//! and as two normal powers for the subnormal tail. Overflow returns `+inf` above
//! `88.72284`; below `-103.97208` the result is `0`.
//!
//! ## `tanh(x)`
//!
//! For `|x| < 0.5`: the odd Taylor polynomial
//! `x*(1 + x^2*(-1/3 + x^2*(2/15 + x^2*(-17/315 + x^2*(62/2835 + x^2*(-1382/155925 +
//! x^2*(21844/6081075)))))))`. For `0.5 <= |x| <= 9`: `sign(x) * (1 - 2/(exp(2|x|)+1))`;
//! above 9 the result is `±1`.
//!
//! ## `sigmoid(x)`
//!
//! `1/(1+exp(-|x|))` for `x >= 0`, `exp(-|x|)/(1+exp(-|x|))` for `x < 0`.
//!
//! Max error against an `f64` oracle over the whole `f32` range is checked by the tests and
//! declared by the kernel class: 16 ulp or 1e-6 absolute (the tests hold it to a tighter
//! sample grid; the bound is conservative and identical for every implementation).
//!
//! Serves: softmax, GRU gates, SOM Gaussian neighbourhood.

use crate::Impl;
use crate::class::KernelClass;
use crate::kernel_spec;

/// `ln(2)` high part, exact in f32 (`0x3f317200`).
pub(crate) const LN2_HI: f32 = 0.693_145_75;
/// `ln(2) - LN2_HI`, rounded to f32 (`0x35bfbe8e`).
pub(crate) const LN2_LO: f32 = 1.428_606_8e-6;
/// `log2(e)` rounded to f32.
pub(crate) const LOG2E: f32 = std::f32::consts::LOG2_E;

// e^r coefficients (degree 6 Taylor has max |r| = ln(2)/2 ~ 0.3466, truncation error < 2e-8).
pub(crate) const E0: f32 = 1.0;
pub(crate) const E1: f32 = 1.0;
pub(crate) const E2: f32 = 0.5;
pub(crate) const E3: f32 = 1.0 / 6.0;
pub(crate) const E4: f32 = 1.0 / 24.0;
pub(crate) const E5: f32 = 1.0 / 120.0;
pub(crate) const E6: f32 = 1.0 / 720.0;

// tanh odd coefficients: x - x^3/3 + 2x^5/15 - 17x^7/315 + 62x^9/2835 - 1382x^11/155925
// + 21844x^13/6081075.
const T3: f32 = -1.0 / 3.0;
const T5: f32 = 2.0 / 15.0;
const T7: f32 = -17.0 / 315.0;
const T9: f32 = 62.0 / 2835.0;
const T11: f32 = -1382.0 / 155_925.0;
const T13: f32 = 21_844.0 / 6_081_075.0;

/// Fast-path range of `exp`: `exp` is a normal (non-subnormal) f32 for `x >= -87`.
const EXP_FAST_MIN: f32 = -87.0;
const EXP_FAST_MAX: f32 = 88.0;
/// `exp(88.72284)` overflows f32.
const EXP_OVERFLOW: f32 = 88.722_84;
/// Below `-103.97208` even the smallest subnormal rounds to zero.
const EXP_UNDERFLOW: f32 = -103.972_08;

/// `exp` for one value with the fast polynomial on its safe range and the portable tail
/// otherwise; used by softmax.
#[inline]
pub(crate) fn exp_lane(v: f32) -> f32 {
    if v.is_finite() && (EXP_FAST_MIN..=EXP_FAST_MAX).contains(&v) {
        exp_poly(v)
    } else {
        exp_portable(v)
    }
}

/// `2^k` as a normal f32 for `-126 <= k <= 127`.
#[inline]
fn pow2_normal(k_i: i32) -> f32 {
    f32::from_bits((k_i + 127).cast_unsigned() << 23)
}

/// The shared range-reduction polynomial; valid for `EXP_FAST_MIN <= x <= EXP_FAST_MAX`.
#[allow(
    clippy::inline_always,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]
#[inline(always)]
fn exp_poly(x: f32) -> f32 {
    let t = x * LOG2E;
    // Round half away from zero: copysign(0.5, t) then truncation toward zero.
    let half = f32::from_bits((t.to_bits() & 0x8000_0000) | 0.5f32.to_bits());
    let k_i = (t + half) as i32;
    let k = k_i as f32;
    let r = (x - k * LN2_HI) - k * LN2_LO;
    let p = (((((E6 * r + E5) * r + E4) * r + E3) * r + E2) * r + E1) * r + E0;
    p * pow2_normal(k_i)
}

/// Specification of `f32-exp` for one value. Deterministic; no libm.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn exp_portable(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if x > EXP_OVERFLOW {
        return f32::INFINITY;
    }
    if x < EXP_UNDERFLOW {
        return 0.0;
    }
    if (EXP_FAST_MIN..=EXP_FAST_MAX).contains(&x) {
        return exp_poly(x);
    }
    let t = x * LOG2E;
    let half = f32::from_bits((t.to_bits() & 0x8000_0000) | 0.5f32.to_bits());
    let k_i = (t + half) as i32;
    let k = k_i as f32;
    let r = (x - k * LN2_HI) - k * LN2_LO;
    let p = (((((E6 * r + E5) * r + E4) * r + E3) * r + E2) * r + E1) * r + E0;
    // Split the scale so both factors are normal even for the subnormal tail.
    let k1 = k_i / 2;
    let k2 = k_i - k1;
    (p * pow2_normal(k1)) * pow2_normal(k2)
}

/// Shared in-range `tanh` (finite, `|x| <= 9`); used by the portable function and the SIMD body.
#[allow(clippy::inline_always)]
#[inline(always)]
fn tanh_fast(x: f32) -> f32 {
    let ax = x.abs();
    let x2 = x * x;
    let mut p = T13;
    p = T11 + x2 * p;
    p = T9 + x2 * p;
    p = T7 + x2 * p;
    p = T5 + x2 * p;
    p = T3 + x2 * p;
    let poly = x * (1.0 + x2 * p);
    let e = exp_poly(2.0 * ax);
    let mag = 1.0 - 2.0 / (e + 1.0);
    let exp_signed = if x < 0.0 { -mag } else { mag };
    if ax < 0.5 { poly } else { exp_signed }
}

/// Specification of `f32-tanh` for one value. Deterministic; no libm.
#[must_use]
pub fn tanh_portable(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if x == f32::INFINITY {
        return 1.0;
    }
    if x == f32::NEG_INFINITY {
        return -1.0;
    }
    if x.abs() > 9.0 {
        return if x < 0.0 { -1.0 } else { 1.0 };
    }
    tanh_fast(x)
}

/// Shared in-range `sigmoid` (finite, `|x| <= 87`).
#[allow(clippy::inline_always)]
#[inline(always)]
fn sigmoid_fast(x: f32) -> f32 {
    let e = exp_poly(-x.abs());
    let denom = 1.0 + e;
    if x >= 0.0 { 1.0 / denom } else { e / denom }
}

/// Specification of `f32-sigmoid` for one value. Deterministic; no libm.
#[must_use]
pub fn sigmoid_portable(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    let ax = x.abs();
    if ax <= 87.0 {
        return sigmoid_fast(x);
    }
    let e = exp_portable(-ax);
    let denom = 1.0 + e;
    if x >= 0.0 { 1.0 / denom } else { e / denom }
}

/// Portable `f32-exp` slice kernel.
pub fn exp_slice_portable(v: &mut [f32]) {
    for x in v {
        *x = exp_portable(*x);
    }
}

/// Portable `f32-tanh` slice kernel.
pub fn tanh_slice_portable(v: &mut [f32]) {
    for x in v {
        *x = tanh_portable(*x);
    }
}

/// Portable `f32-sigmoid` slice kernel.
pub fn sigmoid_slice_portable(v: &mut [f32]) {
    for x in v {
        *x = sigmoid_portable(*x);
    }
}

/// Shared tier-2 body for `exp_slice`: fixed 8-lane chunks, in-range lanes use the branchless
/// polynomial, out-of-range or special lanes fall back to the canonical scalar function.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn exp_slice_body_wide(v: &mut [f32]) {
    let (chunks, rest) = v.as_chunks_mut::<8>();
    for c in chunks {
        if c.iter()
            .all(|x| x.is_finite() && *x >= EXP_FAST_MIN && *x <= EXP_FAST_MAX)
        {
            for x in c.iter_mut() {
                *x = exp_poly(*x);
            }
        } else {
            for x in c.iter_mut() {
                *x = exp_portable(*x);
            }
        }
    }
    for x in rest {
        *x = exp_portable(*x);
    }
}

/// Shared tier-2 body for `tanh_slice`.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn tanh_slice_body_wide(v: &mut [f32]) {
    let (chunks, rest) = v.as_chunks_mut::<8>();
    for c in chunks {
        if c.iter().all(|x| x.is_finite() && x.abs() <= 9.0) {
            for x in c.iter_mut() {
                *x = tanh_fast(*x);
            }
        } else {
            for x in c.iter_mut() {
                *x = tanh_portable(*x);
            }
        }
    }
    for x in rest {
        *x = tanh_portable(*x);
    }
}

/// Shared tier-2 body for `sigmoid_slice`.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn sigmoid_slice_body_wide(v: &mut [f32]) {
    let (chunks, rest) = v.as_chunks_mut::<8>();
    for c in chunks {
        if c.iter().all(|x| x.is_finite() && x.abs() <= 87.0) {
            for x in c.iter_mut() {
                *x = sigmoid_fast(*x);
            }
        } else {
            for x in c.iter_mut() {
                *x = sigmoid_portable(*x);
            }
        }
    }
    for x in rest {
        *x = sigmoid_portable(*x);
    }
}

type SliceFn = fn(&mut [f32]);

kernel_spec!(pub static EXP_SPEC: SliceFn = {
    id: "f32-exp",
    portable: exp_slice_portable,
    min_len: 32,
    class: KernelClass::Bounded { max_ulp: 16, max_abs: 1e-6 },
    impls: EXP_IMPLS,
});

kernel_spec!(pub static TANH_SPEC: SliceFn = {
    id: "f32-tanh",
    portable: tanh_slice_portable,
    min_len: 32,
    class: KernelClass::Bounded { max_ulp: 16, max_abs: 1e-6 },
    impls: TANH_IMPLS,
});

kernel_spec!(pub static SIGMOID_SPEC: SliceFn = {
    id: "f32-sigmoid",
    portable: sigmoid_slice_portable,
    min_len: 32,
    class: KernelClass::Bounded { max_ulp: 16, max_abs: 1e-6 },
    impls: SIGMOID_IMPLS,
});

#[cfg(target_arch = "x86_64")]
const EXP_IMPLS: &[Impl<SliceFn>] = &[
    crate::arch::f32_elem_x86::exp_avx2_fma::IMPL,
    crate::arch::f32_elem_x86::exp_avx2::IMPL,
    crate::arch::f32_elem_x86::exp_avx::IMPL,
    crate::arch::f32_elem_x86::exp_sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const EXP_IMPLS: &[Impl<SliceFn>] = &[crate::arch::neon_f32::exp_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const EXP_IMPLS: &[Impl<SliceFn>] = &[];

#[cfg(target_arch = "x86_64")]
const TANH_IMPLS: &[Impl<SliceFn>] = &[
    crate::arch::f32_elem_x86::tanh_avx2_fma::IMPL,
    crate::arch::f32_elem_x86::tanh_avx2::IMPL,
    crate::arch::f32_elem_x86::tanh_avx::IMPL,
    crate::arch::f32_elem_x86::tanh_sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const TANH_IMPLS: &[Impl<SliceFn>] = &[crate::arch::neon_f32::tanh_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const TANH_IMPLS: &[Impl<SliceFn>] = &[];

#[cfg(target_arch = "x86_64")]
const SIGMOID_IMPLS: &[Impl<SliceFn>] = &[
    crate::arch::f32_elem_x86::sigmoid_avx2_fma::IMPL,
    crate::arch::f32_elem_x86::sigmoid_avx2::IMPL,
    crate::arch::f32_elem_x86::sigmoid_avx::IMPL,
    crate::arch::f32_elem_x86::sigmoid_sse41::IMPL,
];
#[cfg(target_arch = "aarch64")]
const SIGMOID_IMPLS: &[Impl<SliceFn>] = &[crate::arch::neon_f32::sigmoid_neon::IMPL];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const SIGMOID_IMPLS: &[Impl<SliceFn>] = &[];

#[cfg(test)]
mod tests {
    #![allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::float_cmp
    )] // test fixtures and exact bit checks
    use super::*;
    use crate::defs::testutil::runnable;
    use proptest::prelude::*;

    fn check_one(
        spec: &crate::KernelSpec<SliceFn>,
        scalar: fn(f32) -> f32,
        oracle: fn(f64) -> f64,
        x: f32,
    ) {
        let s = scalar(x);
        let want = oracle(f64::from(x));
        if x.is_nan() {
            assert!(s.is_nan(), "scalar {x}");
        } else {
            assert!(
                spec.class.within_bound(want, s),
                "scalar {x}: got {s:e} oracle {want:e}"
            );
        }
        let mut v = [x];
        for (name, f) in runnable(spec) {
            // The slice kernel below min_len is the portable slice; the implementation itself
            // receives a 1-element slice and must agree within the declared bound too.
            f(&mut v);
            assert!(
                spec.class.within_bound(want, v[0]),
                "{name} on {x:e}: got {:e} oracle {want:e}",
                v[0]
            );
            v[0] = x;
        }
    }

    #[test]
    fn specials_and_golden_bits() {
        for x in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            f32::from_bits(1),
            -f32::from_bits(1),
            1.0,
            -1.0,
            88.0,
            -87.0,
            -103.0,
            -104.0,
            100.0,
            -200.0,
        ] {
            check_one(&EXP_SPEC, exp_portable, f64::exp, x);
            check_one(&TANH_SPEC, tanh_portable, f64::tanh, x);
            check_one(
                &SIGMOID_SPEC,
                sigmoid_portable,
                |v| 1.0 / (1.0 + (-v).exp()),
                x,
            );
        }
        // Deterministic golden bits: no libm, identical on every host and disable profile.
        assert_eq!(exp_portable(0.0).to_bits(), 1.0f32.to_bits());
        assert_eq!(exp_portable(1.0).to_bits(), 0x402d_f854);
        assert_eq!(exp_portable(-1.0).to_bits(), 0x3ebc_5ab2);
        assert_eq!(tanh_portable(0.0).to_bits(), 0.0f32.to_bits());
        assert_eq!(tanh_portable(-0.0).to_bits(), (-0.0f32).to_bits());
        assert_eq!(tanh_portable(1.0).to_bits(), 0x3f42_f7d6);
        assert_eq!(sigmoid_portable(0.0).to_bits(), 0.5f32.to_bits());
        assert_eq!(sigmoid_portable(1.0).to_bits(), 0x3f3b_26a8);
        assert_eq!(sigmoid_portable(-1.0).to_bits(), 0x3e89_b2b1);
    }

    #[test]
    fn grid_accuracy_against_f64() {
        let mut points = Vec::new();
        let mut x = -110.0f32;
        while x <= 90.0 {
            points.push(x);
            x += 0.01;
        }
        for i in 0..2000 {
            points.push(-9.0 + i as f32 * 0.009);
            points.push((i as f32 - 1000.0) * 0.001);
        }
        for x in points {
            check_one(&EXP_SPEC, exp_portable, f64::exp, x);
            check_one(&TANH_SPEC, tanh_portable, f64::tanh, x);
            check_one(
                &SIGMOID_SPEC,
                sigmoid_portable,
                |v| 1.0 / (1.0 + (-v).exp()),
                x,
            );
        }
    }

    fn slice_check(spec: &crate::KernelSpec<SliceFn>, oracle: fn(f64) -> f64) {
        let inputs: Vec<f32> = (-100..=100)
            .map(|i| i as f32 * 0.9)
            .chain([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0])
            .collect();
        for len in 0..=140usize {
            let mut v = inputs[..len.min(inputs.len())].to_vec();
            let want: Vec<f64> = v.iter().map(|&x| oracle(f64::from(x))).collect();
            for (name, f) in runnable(spec) {
                let mut w = v.clone();
                f(&mut w);
                for i in 0..w.len() {
                    assert!(
                        spec.class.within_bound(want[i], w[i]),
                        "{name} len {len} [{i}]: got {:e} oracle {:e}",
                        w[i],
                        want[i]
                    );
                }
            }
            v.clear();
        }
        // Every alignment of the start pointer.
        let base: Vec<f32> = (0..300).map(|i| i as f32 * 0.05 - 7.5).collect();
        for off in 0..=64 {
            let src = &base[off..off + 64];
            let want: Vec<f64> = src.iter().map(|&x| oracle(f64::from(x))).collect();
            for (name, f) in runnable(spec) {
                let mut w = src.to_vec();
                f(&mut w);
                for i in 0..w.len() {
                    assert!(
                        spec.class.within_bound(want[i], w[i]),
                        "{name} off {off} [{i}]"
                    );
                }
            }
        }
    }

    #[test]
    fn slice_lengths_and_alignments() {
        slice_check(&EXP_SPEC, f64::exp);
        slice_check(&TANH_SPEC, f64::tanh);
        slice_check(&SIGMOID_SPEC, |v| 1.0 / (1.0 + (-v).exp()));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]
        #[test]
        fn random_slices(
            v in proptest::collection::vec(-100.0f32..=100.0, 0..=300),
        ) {
            for (spec, oracle) in [
                (&EXP_SPEC, f64::exp as fn(f64) -> f64),
                (&TANH_SPEC, f64::tanh as fn(f64) -> f64),
                (&SIGMOID_SPEC, (|x: f64| 1.0 / (1.0 + (-x).exp())) as fn(f64) -> f64),
            ] {
                let want: Vec<f64> = v.iter().map(|&x| oracle(f64::from(x))).collect();
                for (name, f) in runnable(spec) {
                    let mut w = v.clone();
                    f(&mut w);
                    for i in 0..w.len() {
                        assert!(
                            spec.class.within_bound(want[i], w[i]),
                            "{name} [{i}] on {:e}: got {:e} oracle {:e}",
                            v[i],
                            w[i],
                            want[i]
                        );
                    }
                }
            }
        }
    }
}
