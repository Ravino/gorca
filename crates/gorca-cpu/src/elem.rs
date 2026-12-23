// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic elementary functions and masked softmax (ADR-0038 section 2.2, NC-4).
//!
//! The scalar functions ([`exp`], [`tanh`], [`sigmoid`]) are the canonical specification: a
//! portable polynomial/rational approximation with no libm call, bit-identical on every host
//! and under every disable profile. Training/checkpoints use them; inference may call the
//! slice wrappers, which dispatch to the vectorised implementation above `min_len` (32) and
//! are `Bounded`. The published coefficients and error bound are in
//! [`crate::defs::f32_elem`].

use crate::defs::f32_elem::{
    EXP_SPEC, SIGMOID_SPEC, TANH_SPEC, exp_portable, sigmoid_portable, tanh_portable,
};
use crate::defs::f32_softmax::{SPEC as SOFTMAX_SPEC, softmax_masked_portable};
use crate::table::kernels;

/// Canonical deterministic `exp(x)` (no libm; same bits on every host).
#[must_use]
pub fn exp(x: f32) -> f32 {
    exp_portable(x)
}

/// Canonical deterministic `tanh(x)` (no libm; same bits on every host).
#[must_use]
pub fn tanh(x: f32) -> f32 {
    tanh_portable(x)
}

/// Canonical deterministic `sigmoid(x)` (no libm; same bits on every host).
#[must_use]
pub fn sigmoid(x: f32) -> f32 {
    sigmoid_portable(x)
}

/// In-place `v[i] = exp(v[i])` over a slice (bounded).
pub fn exp_slice(v: &mut [f32]) {
    if v.len() < EXP_SPEC.min_len {
        super::defs::f32_elem::exp_slice_portable(v);
    } else {
        (kernels().f32_exp)(v);
    }
}

/// In-place `v[i] = tanh(v[i])` over a slice (bounded).
pub fn tanh_slice(v: &mut [f32]) {
    if v.len() < TANH_SPEC.min_len {
        super::defs::f32_elem::tanh_slice_portable(v);
    } else {
        (kernels().f32_tanh)(v);
    }
}

/// In-place `v[i] = sigmoid(v[i])` over a slice (bounded).
pub fn sigmoid_slice(v: &mut [f32]) {
    if v.len() < SIGMOID_SPEC.min_len {
        super::defs::f32_elem::sigmoid_slice_portable(v);
    } else {
        (kernels().f32_sigmoid)(v);
    }
}

/// Stable masked softmax in place (bounded values; see [`crate::defs::f32_softmax`] for the
/// exact mask and NaN rules). A mask shorter than `scores` fails closed (no-op).
pub fn softmax_masked(scores: &mut [f32], mask: &[bool]) {
    if mask.len() < scores.len() {
        return;
    }
    if scores.len() < SOFTMAX_SPEC.min_len {
        softmax_masked_portable(scores, mask);
    } else {
        (kernels().f32_softmax_masked)(scores, mask);
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::float_cmp
    )] // test fixtures and exact bit checks
    use super::*;

    #[test]
    fn scalar_and_slice_paths_agree() {
        let base: Vec<f32> = (-100..=100).map(|i| i as f32 * 0.37).collect();
        for &x in &base {
            assert_eq!(exp(x).to_bits(), exp_portable(x).to_bits());
            assert_eq!(tanh(x).to_bits(), tanh_portable(x).to_bits());
            assert_eq!(sigmoid(x).to_bits(), sigmoid_portable(x).to_bits());
        }
        for n in [0usize, 1, 31, 32, 33, 100, 201] {
            let mut v = base[..n.min(base.len())].to_vec();
            let want: Vec<f32> = v.iter().map(|&x| exp(x)).collect();
            exp_slice(&mut v);
            for i in 0..v.len() {
                assert!(
                    EXP_SPEC.class.within_bound(f64::from(want[i]), v[i]),
                    "exp n={n} [{i}]: {} vs {}",
                    v[i],
                    want[i]
                );
            }
            let mut v = base[..n.min(base.len())].to_vec();
            let want: Vec<f32> = v.iter().map(|&x| tanh(x)).collect();
            tanh_slice(&mut v);
            for i in 0..v.len() {
                assert!(
                    TANH_SPEC.class.within_bound(f64::from(want[i]), v[i]),
                    "tanh n={n} [{i}]"
                );
            }
            let mut v = base[..n.min(base.len())].to_vec();
            let want: Vec<f32> = v.iter().map(|&x| sigmoid(x)).collect();
            sigmoid_slice(&mut v);
            for i in 0..v.len() {
                assert!(
                    SIGMOID_SPEC.class.within_bound(f64::from(want[i]), v[i]),
                    "sigmoid n={n} [{i}]"
                );
            }
        }
    }

    #[test]
    fn softmax_wrapper_rules() {
        let mut s = vec![1.0f32, 2.0, 3.0, 4.0];
        let m = [true, false, true, true];
        softmax_masked(&mut s, &m);
        assert_eq!(s[1], 0.0);
        assert!(s[0] > 0.0 && s[2] > 0.0 && s[3] > 0.0);
        let sum: f32 = s.iter().sum();
        assert!((sum - 1.0).abs() < 1e-5);
        // Short mask: no-op.
        let mut s2 = vec![1.0f32, 2.0];
        let before = s2.clone();
        softmax_masked(&mut s2, &[true]);
        assert_eq!(s2, before);
    }
}
