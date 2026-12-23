// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit-mask block fusion (`fusion.v1`), canonical Q16 similarity and the Degtyar
//! finite-shift negative case (ADR-0037 §3.3, Proposition C).
//!
//! Fusion weights are computed exactly in `f64` from positive per-mille integer priors over the
//! present views only. An empty mask is never representable as a [`ViewSet`] and returns `None`.
//! The fused vector is `unit_f32([sqrt(w_m) * h_m]_m)` in fixed view order with zero blocks for
//! absent views, giving `cos(q_i, q_j) = sum_m sqrt(w_i,m w_j,m) cos(h_i,m, h_j,m)`.

use std::sync::Arc;

use crate::views::{BLOCK, COMMON_DIM, VIEW_COUNT, View, ViewSet};

/// Version of the uniform prior table.
pub const FUSION_VERSION: &str = "fusion.v1";
/// Uniform per-mille priors over the five views.
pub const DEFAULT_PRIORS_MILLI: [u16; VIEW_COUNT] = [1000; VIEW_COUNT];

/// Fusion parameters. `prior_milli` entries are `1..=1000` for present views; zero is allowed
/// only for a view absent from every node sharing the parameter set.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FuseParams {
    /// Table version (`fusion.v1`).
    pub version: &'static str,
    /// Per-view priors in per-mille.
    pub prior_milli: [u16; VIEW_COUNT],
}

impl FuseParams {
    /// `fusion.v1` uniform priors.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            version: FUSION_VERSION,
            prior_milli: DEFAULT_PRIORS_MILLI,
        }
    }
}

impl Default for FuseParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// Normalised fusion weights over the present views of `v`, or `None` when the priors are
/// invalid for the mask (fail closed). Absent views have weight exactly `0.0`; present weights
/// are strictly positive and sum to 1.
#[must_use]
pub fn weights(v: &ViewSet, p: &FuseParams) -> Option<[f64; VIEW_COUNT]> {
    weights_for_mask(v.mask(), p)
}

fn weights_for_mask(mask: u8, p: &FuseParams) -> Option<[f64; VIEW_COUNT]> {
    if mask == 0 || mask & !crate::views::ALL_VIEWS_MASK != 0 {
        return None;
    }
    let mut total = 0u32;
    for view in View::ALL {
        if mask & view.bit() != 0 {
            let prior = p.prior_milli[view.index()];
            if prior == 0 || prior > 1000 {
                return None;
            }
            total += u32::from(prior);
        }
    }
    if total == 0 {
        return None;
    }
    let mut out = [0.0f64; VIEW_COUNT];
    for view in View::ALL {
        if mask & view.bit() != 0 {
            out[view.index()] = f64::from(p.prior_milli[view.index()]) / f64::from(total);
        }
    }
    Some(out)
}

/// Fuse `v` into a unit D=512 block vector, or `None` when the mask/priors are invalid.
///
/// Block scaling `sqrt(w_m)` is computed in `f64`; the full 512-slot norm is accumulated in
/// fixed index order in `f64`, and the normalised values are cast to `f32`.
#[must_use]
pub fn fuse(v: &ViewSet, p: &FuseParams) -> Option<Arc<[f32]>> {
    let w = weights(v, p)?;
    let mut temp = [0.0f64; COMMON_DIM];
    for (view, slice) in v.iter() {
        let scale = w[view.index()].sqrt();
        if !scale.is_finite() {
            return None;
        }
        let (off, dim) = BLOCK[view.index()];
        if slice.len() != dim {
            return None;
        }
        for (j, &x) in slice.iter().enumerate() {
            temp[off + j] = scale * f64::from(x);
        }
    }
    let mut sum_sq = 0.0f64;
    for x in temp {
        sum_sq += x * x;
    }
    let norm = sum_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some(unit_f32_from_f64(&temp, norm))
}

#[allow(clippy::cast_possible_truncation)]
fn unit_f32_from_f64(values: &[f64], norm: f64) -> Arc<[f32]> {
    values
        .iter()
        .map(|&x| (x / norm) as f32)
        .collect::<Vec<f32>>()
        .into()
}

/// Quantise a cosine in `[-1, 1]` to non-negative Q16 (`round_half_up(max(c, 0) * 65535)`).
#[must_use]
pub fn q16_from_cosine(c: f64) -> u16 {
    let c = if c.is_nan() { 0.0 } else { c.clamp(-1.0, 1.0) };
    let x = c.max(0.0) * 65_535.0;
    let rounded = (x + 0.5).floor();
    if rounded <= 0.0 {
        0
    } else if rounded >= 65_535.0 {
        65_535
    } else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            rounded as u16
        }
    }
}

/// Canonical per-vector cosine quantised to Q16.
#[must_use]
pub fn cos_q16(a: &[f32], b: &[f32]) -> u16 {
    q16_from_cosine(f64::from(canonical_cosine(a, b)))
}

/// Allocation-free canonical cosine for vectors up to `COMMON_DIM` length: both inputs are
/// unit-normalised in `f64` in fixed order, then the fixed scalar dot product runs in `f32`.
/// Bit-identical to [`gorca_vector::cosine`]; larger inputs fall back to it.
fn canonical_cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() > COMMON_DIM || b.len() > COMMON_DIM {
        return gorca_vector::cosine(a, b);
    }
    let mut an = [0.0f32; COMMON_DIM];
    let mut bn = [0.0f32; COMMON_DIM];
    unit_into(a, &mut an);
    unit_into(b, &mut bn);
    let n = a.len().min(b.len());
    let mut sum = 0.0f32;
    for i in 0..n {
        sum += an[i] * bn[i];
    }
    sum
}

#[allow(clippy::cast_possible_truncation)]
fn unit_into(v: &[f32], out: &mut [f32; COMMON_DIM]) {
    unit_into_slice(v, &mut out[..v.len()]);
}

/// Normalise `v` into `out` (same length as `v`) in `f64` fixed order, reproducing
/// `gorca_vector::unit_arc` bit-for-bit.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn unit_into_slice(v: &[f32], out: &mut [f32]) {
    let mut sum_sq = 0.0f64;
    for &x in v {
        let xf = f64::from(x);
        sum_sq += xf * xf;
    }
    let norm = sum_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        out.fill(0.0);
        return;
    }
    for (dst, &x) in out.iter_mut().zip(v.iter()) {
        *dst = (f64::from(x) / norm) as f32;
    }
}

/// Canonical cosine with the first operand already normalised (`a_unit`, matching
/// `unit_into(a)`) and the second's precomputed stored `b_norm`. Bit-identical to
/// `canonical_cosine(a, b)` when `b_norm` is `norm_f64(b)`; `a_unit` must have length
/// `a.len()`.
#[allow(clippy::float_cmp)] // exact 1.0 means the division is a bit-exact no-op
pub(crate) fn canonical_cosine_prepared(a_unit: &[f32], b: &[f32], b_norm: f64) -> f32 {
    let n = a_unit.len().min(b.len());
    let mut sum = 0.0f32;
    if b_norm == 1.0 {
        for (&x, &y) in a_unit[..n].iter().zip(&b[..n]) {
            sum += x * y;
        }
    } else if b_norm == 0.0 || !b_norm.is_finite() {
        // Matches unit_into's all-zero output for an invalid/zero norm.
    } else {
        #[allow(clippy::cast_possible_truncation)]
        for (&x, &y) in a_unit[..n].iter().zip(&b[..n]) {
            let bn = (f64::from(y) / b_norm) as f32;
            sum += x * bn;
        }
    }
    sum
}

/// Maximum fused cosine between two masks when they agree on every shared view
/// (`mcap(A, B)` in ADR-0037 §3.4.1), computed in `f64` with the per-mille priors.
/// Returns `None` when either mask is empty/invalid, the masks are disjoint, or a present
/// prior is outside `1..=1000`.
#[must_use]
pub fn mask_ceiling(a: u8, b: u8, p: &FuseParams) -> Option<f64> {
    let pa = prior_sum(a, &p.prior_milli)?;
    let pb = prior_sum(b, &p.prior_milli)?;
    let inter = a & b;
    if inter == 0 {
        return None;
    }
    let denom = (f64::from(pa) * f64::from(pb)).sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return None;
    }
    let mut sum = 0.0f64;
    for view in View::ALL {
        if inter & view.bit() != 0 {
            sum += f64::from(p.prior_milli[view.index()]) / denom;
        }
    }
    Some(sum.clamp(0.0, 1.0))
}

fn prior_sum(mask: u8, priors: &[u16; VIEW_COUNT]) -> Option<u32> {
    if mask == 0 || mask & !crate::views::ALL_VIEWS_MASK != 0 {
        return None;
    }
    let mut total = 0u32;
    for view in View::ALL {
        if mask & view.bit() != 0 {
            let prior = priors[view.index()];
            if prior == 0 || prior > 1000 {
                return None;
            }
            total += u32::from(prior);
        }
    }
    Some(total)
}

/// Mask-ceiling-scaled fused threshold (`similarity.v2`, ADR-0037 §3.4.1):
/// `round_half_up(tau_base * clamp(mcap(A,B), 0, 1))`. Returns `None` when `mask_ceiling`
/// fails closed (disjoint/invalid masks or priors).
#[must_use]
pub fn effective_tau_q16(tau_base: u16, a: u8, b: u8, p: &FuseParams) -> Option<u16> {
    let mcap = mask_ceiling(a, b, p)?;
    let scaled = f64::from(tau_base) * mcap.clamp(0.0, 1.0);
    let rounded = (scaled + 0.5).floor();
    if rounded <= 0.0 {
        Some(0)
    } else if rounded >= 65_535.0 {
        Some(65_535)
    } else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            Some(rounded as u16)
        }
    }
}

/// Fused cosine via the block formula: canonical per-view f32 cosines combined in `f64` in
/// fixed view order. Returns 0 when either mask/prior set is invalid or the masks share no view.
#[must_use]
pub fn fused_cos_q16(a: &ViewSet, b: &ViewSet, p: &FuseParams) -> u16 {
    match fused_cos_f64(a, b, p) {
        Some(c) => q16_from_cosine(c),
        None => 0,
    }
}

/// Fused block-formula cosine in `f64` before clamping/quantisation.
pub(crate) fn fused_cos_f64(a: &ViewSet, b: &ViewSet, p: &FuseParams) -> Option<f64> {
    PreparedFusedQuery::new(a, p)?.score_f64(b)
}

/// Query-side precomputation for repeated masked fused scans: the query's normalized view
/// blocks, its fusion weights, and per-mask candidate weights/scales are computed once. Scores
/// reproduce [`fused_cos_q16`] bit-for-bit using the precomputed stored norms of each candidate.
pub(crate) struct PreparedFusedQuery {
    mask: u8,
    q_unit: [f32; COMMON_DIM],
    valid_masks: [bool; 32],
    scales: [[f64; VIEW_COUNT]; 32],
}

impl PreparedFusedQuery {
    /// Prepare `q` for scanning under `p`; `None` when the query mask/priors fail closed.
    #[must_use]
    pub(crate) fn new(q: &ViewSet, p: &FuseParams) -> Option<Self> {
        let qw = weights(q, p)?;
        let mut q_unit = [0.0f32; COMMON_DIM];
        for (view, va) in q.iter() {
            let (off, dim) = BLOCK[view.index()];
            if va.len() != dim {
                return None;
            }
            unit_into_slice(va, &mut q_unit[off..off + dim]);
        }
        let mut valid_masks = [false; 32];
        let mut scales = [[0.0f64; VIEW_COUNT]; 32];
        for m in 1..=31usize {
            #[allow(clippy::cast_possible_truncation)]
            let Some(cw) = weights_for_mask(m as u8, p) else {
                continue;
            };
            valid_masks[m] = true;
            for view in View::ALL {
                scales[m][view.index()] = (qw[view.index()] * cw[view.index()]).sqrt();
            }
        }
        Some(Self {
            mask: q.mask(),
            q_unit,
            valid_masks,
            scales,
        })
    }

    /// Mask-adjusted fused cosine in `f64`, or `None` when masks/priors are invalid or disjoint.
    #[allow(clippy::float_cmp)] // exact stored norm 1.0 selects the division-free path
    pub(crate) fn score_f64(&self, b: &ViewSet) -> Option<f64> {
        let mask = b.mask();
        let slot = usize::from(mask);
        if slot == 0 || !self.valid_masks[slot] || self.mask & mask == 0 {
            return None;
        }
        let shared = self.mask & mask;
        // Gather the shared views in fixed order. Each view's f32 dot still runs in canonical
        // left-to-right dimension order; shared-prefix dimensions are interleaved across views
        // to overlap independent add chains and vector loads without reassociating any sum.
        let mut views_q: [&[f32]; VIEW_COUNT] = [&[]; VIEW_COUNT];
        let mut views_v: [&[f32]; VIEW_COUNT] = [&[]; VIEW_COUNT];
        let mut views_norm = [1.0f64; VIEW_COUNT];
        let mut views_len = [0usize; VIEW_COUNT];
        let mut views_scale = [0.0f64; VIEW_COUNT];
        let mut count = 0usize;
        let mut common_len = usize::MAX;
        let mut all_unit = true;
        for view in View::ALL {
            if shared & view.bit() == 0 {
                continue;
            }
            let (off, dim) = BLOCK[view.index()];
            let (vb, nb) = b.slot(view)?;
            let n = dim.min(vb.len());
            if nb == 0.0 || !nb.is_finite() {
                // canonical cosine with a zero/non-finite norm contributes exactly zero.
                continue;
            }
            if nb != 1.0 {
                all_unit = false;
            }
            views_q[count] = &self.q_unit[off..off + dim];
            views_v[count] = vb;
            views_norm[count] = nb;
            views_len[count] = n;
            views_scale[count] = self.scales[slot][view.index()];
            if n < common_len {
                common_len = n;
            }
            count += 1;
        }
        if count == 0 {
            return Some(0.0);
        }
        let mut sums = [0.0f32; VIEW_COUNT];
        if all_unit {
            match count {
                1 => {
                    let q0 = &views_q[0][..common_len];
                    let v0 = &views_v[0][..common_len];
                    for (&x, &y) in q0.iter().zip(v0) {
                        sums[0] += x * y;
                    }
                }
                2 => {
                    let (q0, v0) = (&views_q[0][..common_len], &views_v[0][..common_len]);
                    let (q1, v1) = (&views_q[1][..common_len], &views_v[1][..common_len]);
                    for d in 0..common_len {
                        sums[0] += q0[d] * v0[d];
                        sums[1] += q1[d] * v1[d];
                    }
                }
                3 => {
                    let (q0, v0) = (&views_q[0][..common_len], &views_v[0][..common_len]);
                    let (q1, v1) = (&views_q[1][..common_len], &views_v[1][..common_len]);
                    let (q2, v2) = (&views_q[2][..common_len], &views_v[2][..common_len]);
                    for d in 0..common_len {
                        sums[0] += q0[d] * v0[d];
                        sums[1] += q1[d] * v1[d];
                        sums[2] += q2[d] * v2[d];
                    }
                }
                4 => {
                    let (q0, v0) = (&views_q[0][..common_len], &views_v[0][..common_len]);
                    let (q1, v1) = (&views_q[1][..common_len], &views_v[1][..common_len]);
                    let (q2, v2) = (&views_q[2][..common_len], &views_v[2][..common_len]);
                    let (q3, v3) = (&views_q[3][..common_len], &views_v[3][..common_len]);
                    for d in 0..common_len {
                        sums[0] += q0[d] * v0[d];
                        sums[1] += q1[d] * v1[d];
                        sums[2] += q2[d] * v2[d];
                        sums[3] += q3[d] * v3[d];
                    }
                }
                _ => {
                    for d in 0..common_len {
                        for lane in 0..count {
                            sums[lane] += views_q[lane][d] * views_v[lane][d];
                        }
                    }
                }
            }
            for lane in 0..count {
                let tail = common_len..views_len[lane];
                if tail.is_empty() {
                    continue;
                }
                for (&x, &y) in views_q[lane][tail.clone()].iter().zip(&views_v[lane][tail]) {
                    sums[lane] += x * y;
                }
            }
        } else {
            for d in 0..common_len {
                for lane in 0..count {
                    let norm = views_norm[lane];
                    if norm == 1.0 {
                        sums[lane] += views_q[lane][d] * views_v[lane][d];
                    } else {
                        #[allow(clippy::cast_possible_truncation)]
                        let bn = (f64::from(views_v[lane][d]) / norm) as f32;
                        sums[lane] += views_q[lane][d] * bn;
                    }
                }
            }
            for lane in 0..count {
                let norm = views_norm[lane];
                if norm == 1.0 {
                    for d in common_len..views_len[lane] {
                        sums[lane] += views_q[lane][d] * views_v[lane][d];
                    }
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    for d in common_len..views_len[lane] {
                        let bn = (f64::from(views_v[lane][d]) / norm) as f32;
                        sums[lane] += views_q[lane][d] * bn;
                    }
                }
            }
        }
        let mut sum = 0.0f64;
        for lane in 0..count {
            sum += views_scale[lane] * f64::from(sums[lane]);
        }
        Some(sum)
    }

    /// Convenience scalar quantised score.
    pub(crate) fn score_q16(&self, b: &ViewSet) -> Option<u16> {
        self.score_f64(b).map(q16_from_cosine)
    }
}

/// Reference materialized fused cosine for non-standard long queries (fallback only).
#[allow(clippy::cast_possible_truncation)]
fn materialized_fused_cos_q16_reference(
    q_aug: &[f32],
    candidate: &ViewSet,
    p: &FuseParams,
) -> Option<u16> {
    let w = weights(candidate, p)?;
    let mut temp = [0.0f64; COMMON_DIM];
    for (view, slice) in candidate.iter() {
        let scale = w[view.index()].sqrt();
        if !scale.is_finite() {
            return None;
        }
        let (off, dim) = BLOCK[view.index()];
        if slice.len() != dim {
            return None;
        }
        for (j, &x) in slice.iter().enumerate() {
            temp[off + j] = scale * f64::from(x);
        }
    }
    let mut sum_sq = 0.0f64;
    for x in temp {
        sum_sq += x * x;
    }
    let norm = sum_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    let mut fused = [0.0f32; COMMON_DIM];
    for (dst, &x) in fused.iter_mut().zip(temp.iter()) {
        *dst = (x / norm) as f32;
    }
    Some(q16_from_cosine(f64::from(canonical_cosine(q_aug, &fused))))
}

/// Prepared enriched-query scanner for repeated materialized fused cosines. The normalized
/// query and per-mask fusion weights/scales are computed once; each candidate is fused into
/// fixed stack buffers and scored in place, reproducing `fuse(candidate) + cos_q16(q_aug, fused)`
/// bit-for-bit with no heap allocation.
pub(crate) struct PreparedMaterializedQuery {
    q_unit: [f32; COMMON_DIM],
    q_len: usize,
    valid_masks: [bool; 32],
    scales: [[f64; VIEW_COUNT]; 32],
}

impl PreparedMaterializedQuery {
    /// Prepare an enriched fused query (normally D=512); `None` when query weights fail closed.
    #[must_use]
    pub(crate) fn new(q_aug: &[f32], p: &FuseParams) -> Option<Self> {
        if q_aug.len() > COMMON_DIM {
            return None;
        }
        let mut q_unit = [0.0f32; COMMON_DIM];
        unit_into_slice(q_aug, &mut q_unit[..q_aug.len()]);
        let mut valid_masks = [false; 32];
        let mut scales = [[0.0f64; VIEW_COUNT]; 32];
        for m in 1..=31usize {
            #[allow(clippy::cast_possible_truncation)]
            let Some(cw) = weights_for_mask(m as u8, p) else {
                continue;
            };
            valid_masks[m] = true;
            for view in View::ALL {
                scales[m][view.index()] = cw[view.index()].sqrt();
            }
        }
        Some(Self {
            q_unit,
            q_len: q_aug.len(),
            valid_masks,
            scales,
        })
    }

    /// Materialized fused cosine against `candidate`, or `None` on invalid mask/weights.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::float_cmp)] // exact stored norm 1.0 selects the division-free path
    pub(crate) fn score_q16(&self, candidate: &ViewSet) -> Option<u16> {
        let mask = candidate.mask();
        let slot = usize::from(mask);
        if slot == 0 || !self.valid_masks[slot] {
            return None;
        }
        let scales = &self.scales[slot];
        let mut temp = [0.0f64; COMMON_DIM];
        let mut sum_sq = 0.0f64;
        for (view, slice) in candidate.iter() {
            let scale = scales[view.index()];
            if !scale.is_finite() {
                return None;
            }
            let (off, dim) = BLOCK[view.index()];
            if slice.len() != dim {
                return None;
            }
            for (j, &x) in slice.iter().enumerate() {
                let v = scale * f64::from(x);
                temp[off + j] = v;
                sum_sq += v * v;
            }
        }
        let norm = sum_sq.sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return None;
        }
        let mut norm_b_sq = 0.0f64;
        let mut fused_blocks = [0.0f32; COMMON_DIM];
        for (view, slice) in candidate.iter() {
            let (off, dim) = BLOCK[view.index()];
            for j in 0..dim.min(slice.len()) {
                let fv = (temp[off + j] / norm) as f32;
                fused_blocks[off + j] = fv;
                let xf = f64::from(fv);
                norm_b_sq += xf * xf;
            }
        }
        let norm_b = norm_b_sq.sqrt();
        if norm_b == 0.0 || !norm_b.is_finite() {
            return Some(0);
        }
        let mut sum = 0.0f32;
        for (view, slice) in candidate.iter() {
            let (off, dim) = BLOCK[view.index()];
            let upto = dim.min(slice.len()).min(self.q_len.saturating_sub(off));
            for j in 0..upto {
                let bn = (f64::from(fused_blocks[off + j]) / norm_b) as f32;
                sum += self.q_unit[off + j] * bn;
            }
        }
        Some(q16_from_cosine(f64::from(sum)))
    }
}

/// Canonical Q16 cosine between an already materialised fused query vector (for example an
/// enriched `q_aug`) and a candidate's block-fused D=512 vector.
///
/// Allocation-free: the candidate is fused into fixed stack buffers and the canonical cosine
/// is computed in place, reproducing `fuse(candidate) + cos_q16(q_aug, fused)` bit-for-bit.
/// For repeated scans reuse [`PreparedMaterializedQuery::new`] and [`PreparedMaterializedQuery::score_q16`].
#[must_use]
pub fn materialized_fused_cos_q16(
    q_aug: &[f32],
    candidate: &ViewSet,
    p: &FuseParams,
) -> Option<u16> {
    if q_aug.len() > COMMON_DIM {
        return materialized_fused_cos_q16_reference(q_aug, candidate, p);
    }
    PreparedMaterializedQuery::new(q_aug, p)?.score_q16(candidate)
}

/// Reference values of the Q16 threshold table (ADR-0037 §3.4).
pub const Q16_REFERENCE: [(f64, u16); 5] = [
    (0.25, 16_384),
    (0.30, 19_661),
    (0.40, 26_214),
    (0.50, 32_768),
    (0.60, 39_321),
];

/// The masked-softmax finite-shift negative case of Degtyar Eq. (2.2): an all-zero mask with
/// `l'_m = l_m + (mu_m - 1) * 1e9` collapses to uniform `0.25` in `f32` while `f64` preserves
/// the logits. This is an offline demonstration only; production fusion never uses a finite
/// shift and returns `None` for an empty mask (Proposition C).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn finite_shift_defect_example(logits: [f64; 4]) -> ([f64; 4], [f64; 4]) {
    fn softmax(l: [f64; 4]) -> [f64; 4] {
        let max = l.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mut e = [0.0f64; 4];
        for i in 0..4 {
            e[i] = (l[i] - max).exp();
        }
        let sum: f64 = e.iter().sum();
        let mut out = [0.0f64; 4];
        for i in 0..4 {
            out[i] = e[i] / sum;
        }
        out
    }
    // f64 preserves the original logits after the empty-mask shift.
    let exact = softmax(logits);
    // In f32 the ULP at 1e9 is 64, so every shifted logit rounds to the same value and
    // softmax returns uniform 0.25 regardless of the original logits.
    let mut shifted = [0.0f64; 4];
    for i in 0..4 {
        let shifted_f32 = (logits[i] as f32) + (-1.0e9f32);
        shifted[i] = f64::from(shifted_f32);
    }
    let collapsed = softmax(shifted);
    (exact, collapsed)
}
