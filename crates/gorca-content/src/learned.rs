// SPDX-License-Identifier: GPL-3.0-or-later
//! Learned projection/fusion/enrichment operators and learned Related ranking (`learned.v1`,
//! ADR-0039 §6, ADR-0037 §3.3/§3.5 hooks).
//!
//! Operators are exact deterministic fixed-order f32/f64 math over verified `gorca.weights.v1`
//! tensors: per-view linear projections to D=512 with LayerNorm affine, explicit-mask masked
//! softmax fusion, one-step residual attention enrichment and `similarity.v3` calibrated fused
//! kNN/ranking. No weights -> closed-form 0.7 path remains untouched; malformed or incompatible
//! packs are rejected by the codec before any operator runs.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)] // bounded dims/Q16 rounding/f32 storage mirror the Python operator reference

use std::sync::Arc;

use gorca_vector::dot as vector_dot;

use crate::error::ContentError;
use crate::fusion::q16_from_cosine;
use crate::rank::{RRF_K, RelatedRanking};
use crate::semantic::{SemanticAlt, SemanticAltKind};
use crate::views::{COMMON_DIM, VIEW_COUNT, View, ViewSet};
use crate::weights::{
    PackHeader, PackKind, SimilarityRow, WEIGHTS_OPERATOR_VERSION, WEIGHTS_OPERATOR_VERSION_V2,
    WeightPack, WeightsError,
};

/// Operator version implemented for learned v1 packs.
pub const LEARNED_OPERATOR_VERSION: &str = WEIGHTS_OPERATOR_VERSION;
/// Operator version implemented for learned v2 packs (attention + enrichment).
pub const LEARNED_OPERATOR_VERSION_V2: &str = WEIGHTS_OPERATOR_VERSION_V2;
/// Ranking parameter version when learned v1 weights are active.
pub const LEARNED_RANK_VERSION: &str = "related.v2+learned.v1";
/// Ranking parameter version when learned v2 weights are active.
pub const LEARNED_RANK_VERSION_V2: &str = "related.v2+learned.v2";

/// Projection row count (common D=512).
const PROJ_OUT: usize = COMMON_DIM;
/// LayerNorm epsilon.
const LN_EPS: f64 = 1e-5;
/// LeakyReLU slope used by the optional attention scoring path.
const LEAKY_SLOPE: f64 = 0.2;
/// 1/n! coefficients for the deterministic exp polynomial, r in [-ln(2)/2, ln(2)/2].
const EXP_COEFFS: [f64; 13] = [
    1.0,
    1.0,
    0.5,
    1.0 / 6.0,
    1.0 / 24.0,
    1.0 / 120.0,
    1.0 / 720.0,
    1.0 / 5_040.0,
    1.0 / 40_320.0,
    1.0 / 362_880.0,
    1.0 / 3_628_800.0,
    1.0 / 39_916_800.0,
    1.0 / 479_001_600.0,
];

/// Deterministic `f64` exponential (range reduction + degree-12 Horner polynomial, no libm).
/// Used instead of `f64::exp` so learned softmax/attention results are bit-identical across
/// hosts and libm versions (ADR-0038 NC-4). Finite inputs in the learned logit range are
/// accurate to a few ulp.
fn deterministic_exp_f64(x: f64) -> f64 {
    // Split ln(2) constants from fdlibm's range reduction.
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
    const INV_LN2: f64 = std::f64::consts::LOG2_E;
    if x > 709.782_712_893_384 {
        return f64::INFINITY;
    }
    if x < -708.0 {
        return 0.0;
    }
    let t = x * INV_LN2;
    let k = if t >= 0.0 {
        (t + 0.5) as i32
    } else {
        (t - 0.5) as i32
    };
    if k < -1022 {
        return 0.0;
    }
    let kf = f64::from(k);
    let r = (x - kf * LN2_HI) - kf * LN2_LO;
    let mut poly = EXP_COEFFS[12];
    for coeff in EXP_COEFFS.iter().take(12).rev() {
        poly = poly * r + coeff;
    }
    let scale = f64::from_bits(((k + 1023) as u64) << 52);
    poly * scale
}

/// A projected view set: each observed view is projected into the common D=512 space and
/// normalized; the learned masked-softmax fused vector is cached alongside it.
#[derive(Clone)]
pub struct ProjectedViewSet {
    mask: u8,
    vectors: [Option<Arc<[f32]>>; VIEW_COUNT],
    fused: Option<Arc<[f32]>>,
}

impl std::fmt::Debug for ProjectedViewSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectedViewSet")
            .field("mask", &self.mask)
            .finish_non_exhaustive()
    }
}

impl ProjectedViewSet {
    /// Availability mask.
    #[must_use]
    pub const fn mask(&self) -> u8 {
        self.mask
    }

    /// Whether `view` is present.
    #[must_use]
    pub fn contains(&self, view: View) -> bool {
        self.mask & view.bit() != 0
    }

    /// Projected unit vector of one view.
    #[must_use]
    pub fn get(&self, view: View) -> Option<&[f32]> {
        self.vectors[view.index()].as_deref()
    }

    /// Cached learned fused vector (unit D=512).
    #[must_use]
    pub fn fused(&self) -> Option<&[f32]> {
        self.fused.as_deref()
    }

    /// Arc clone of the cached fused vector.
    #[must_use]
    pub fn fused_arc(&self) -> Option<Arc<[f32]>> {
        self.fused.clone()
    }

    fn with_fused(mut self, fused: Option<Arc<[f32]>>) -> Self {
        self.fused = fused;
        self
    }
}

/// Result of learned one-step enrichment.
#[derive(Clone)]
pub struct LearnedEnriched {
    fused: Arc<[f32]>,
    inferred_mask: u8,
    inferred_views: [Option<Arc<[f32]>>; VIEW_COUNT],
}

impl std::fmt::Debug for LearnedEnriched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearnedEnriched")
            .field("inferred_mask", &self.inferred_mask)
            .field("vector_len", &self.fused.len())
            .finish_non_exhaustive()
    }
}

impl LearnedEnriched {
    /// Augmented learned fused vector.
    #[must_use]
    pub fn fused(&self) -> &[f32] {
        &self.fused
    }

    /// Inferred view provenance mask.
    #[must_use]
    pub const fn inferred_mask(&self) -> u8 {
        self.inferred_mask
    }

    /// Inferred unit view vector, if any.
    #[must_use]
    pub fn inferred_view(&self, view: View) -> Option<&[f32]> {
        self.inferred_views[view.index()].as_deref()
    }
}

/// Validated, immutable learned operator bundle over one verified pack.
#[derive(Clone)]
pub struct LearnedOperators {
    pack: Arc<WeightPack>,
}

impl std::fmt::Debug for LearnedOperators {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearnedOperators")
            .field("pack_id", &self.pack.header().pack_id)
            .field("pack_version", &self.pack.header().pack_version)
            .field("kind", &self.pack.kind())
            .finish_non_exhaustive()
    }
}

impl LearnedOperators {
    /// Validate all required tensors and shapes, returning an operator bundle.
    ///
    /// # Errors
    /// [`WeightsError`] for missing/wrong-shaped/non-finite tensors or an unsupported operator
    /// version.
    pub fn from_pack(pack: Arc<WeightPack>) -> Result<Self, WeightsError> {
        let header = pack.header();
        let v2 = match header.operator_version.as_str() {
            LEARNED_OPERATOR_VERSION => false,
            LEARNED_OPERATOR_VERSION_V2 => true,
            other => return Err(WeightsError::UnsupportedOperator(other.to_owned())),
        };
        match header.kind {
            PackKind::Own | PackKind::DegtyarAdapter => {}
        }
        for view in [View::Text, View::Struct, View::Layout, View::Code] {
            let name = view.name();
            let dim = view.dim();
            let w = require_dims(
                &pack,
                &format!("projection.W.{name}"),
                &[PROJ_OUT as u32, dim as u32],
            )?;
            if w.len() != PROJ_OUT * dim {
                return Err(WeightsError::InvalidTensor(format!("projection.W.{name}")));
            }
            require_dims(&pack, &format!("projection.b.{name}"), &[PROJ_OUT as u32])?;
            require_dims(
                &pack,
                &format!("layernorm.gamma.{name}"),
                &[PROJ_OUT as u32],
            )?;
            require_dims(&pack, &format!("layernorm.beta.{name}"), &[PROJ_OUT as u32])?;
            let w_id = format!("attention.W.{name}");
            let a_id = format!("attention.a.{name}");
            let has_w = pack.tensor(&w_id).is_some();
            let has_a = pack.tensor(&a_id).is_some();
            if has_w {
                require_dims(&pack, &w_id, &[PROJ_OUT as u32, PROJ_OUT as u32])?;
            }
            if has_a {
                require_dims(&pack, &a_id, &[PROJ_OUT as u32])?;
            }
            if has_w != has_a {
                return Err(WeightsError::InvalidTensor(if has_w { a_id } else { w_id }));
            }
            if v2 && !(has_w && has_a) {
                return Err(WeightsError::MissingTensor(if has_w { a_id } else { w_id }));
            }
        }
        require_dims(&pack, "fusion.logits", &[VIEW_COUNT as u32])?;
        let beta = require_dims(&pack, "enrich.beta_milli", &[VIEW_COUNT as u32])?;
        if beta
            .as_slice()
            .iter()
            .any(|&b| !(0.0..=1000.0).contains(&b))
        {
            return Err(WeightsError::InvalidTensor("enrich.beta_milli".to_owned()));
        }
        let rrf = require_dims(&pack, "rank.rrf_weights", &[6])?;
        if rrf.as_slice().iter().any(|&b| !(0.0..=1000.0).contains(&b)) {
            return Err(WeightsError::InvalidTensor("rank.rrf_weights".to_owned()));
        }
        if header
            .similarity_row(crate::similarity::SpaceId::Fusion)
            .is_none()
        {
            return Err(WeightsError::InvalidSimilarity);
        }
        Ok(Self { pack })
    }

    /// Verified pack metadata.
    #[must_use]
    pub fn header(&self) -> &PackHeader {
        self.pack.header()
    }

    /// Pack id.
    #[must_use]
    pub fn pack_id(&self) -> &str {
        &self.pack.header().pack_id
    }

    /// Pack version.
    #[must_use]
    pub fn pack_version(&self) -> &str {
        &self.pack.header().pack_version
    }

    /// Pack SHA-256 lowercase hex.
    #[must_use]
    pub fn pack_sha256_hex(&self) -> String {
        self.pack.sha256_hex()
    }

    /// Pack kind.
    #[must_use]
    pub fn kind(&self) -> PackKind {
        self.pack.kind()
    }

    /// Metadata-only summary of the verified pack (never includes tensor values).
    #[must_use]
    pub fn summary(&self) -> crate::weights::PackSummary {
        self.pack.summary()
    }

    /// Operator version (validated to `learned.v1` or `learned.v2`).
    #[must_use]
    pub fn operator_version(&self) -> &str {
        &self.pack.header().operator_version
    }

    /// Whether this bundle implements the v2 attention/enrichment operator.
    #[must_use]
    pub fn is_v2(&self) -> bool {
        self.pack.header().operator_version == LEARNED_OPERATOR_VERSION_V2
    }

    /// Ranking parameter version produced by this operator bundle.
    #[must_use]
    pub fn rank_version(&self) -> &'static str {
        if self.is_v2() {
            LEARNED_RANK_VERSION_V2
        } else {
            LEARNED_RANK_VERSION
        }
    }

    /// Similarity row for a space.
    #[must_use]
    pub fn similarity_row(&self, space: crate::similarity::SpaceId) -> Option<SimilarityRow> {
        self.pack.header().similarity_row(space)
    }

    /// Fusion logits `[Text, Struct, Layout, Code, Ocr]`.
    fn fusion_logits(&self) -> Option<&[f32; VIEW_COUNT]> {
        self.pack
            .tensor("fusion.logits")
            .and_then(|t| t.as_slice().try_into().ok())
    }

    /// Enrichment beta per-mille for one view.
    fn enrich_beta_milli(&self, view: View) -> u16 {
        self.pack
            .tensor("enrich.beta_milli")
            .and_then(|t| t.as_slice().get(view.index()).copied())
            .map_or(0, |v| v.round().clamp(0.0, 1000.0) as u16)
    }

    /// Learned RRF list weights in per-mille (`[fused, text, struct, layout, code, graph]`).
    fn rrf_weights(&self) -> [f64; 6] {
        let mut out = [0.0f64; 6];
        if let Some(slice) = self
            .pack
            .tensor("rank.rrf_weights")
            .map(crate::weights::AlignedF32::as_slice)
        {
            for (dst, &v) in out.iter_mut().zip(slice) {
                *dst = f64::from(v) / 1000.0;
            }
        }
        out
    }

    /// Optional attention matrix/vector for a view.
    fn attention(&self, view: View) -> Option<(&[f32], &[f32])> {
        let w = self.pack.tensor(&format!("attention.W.{}", view.name()))?;
        let a = self.pack.tensor(&format!("attention.a.{}", view.name()))?;
        Some((w.as_slice(), a.as_slice()))
    }

    /// Project one view vector into the unit D=512 learned space.
    #[must_use]
    pub fn project(&self, view: View, input: &[f32]) -> Option<Arc<[f32]>> {
        project_view(self, view, input)
    }

    /// Project a whole `ViewSet` into the learned space and cache its fused vector.
    #[must_use]
    pub fn project_viewset(&self, set: &ViewSet) -> Option<ProjectedViewSet> {
        // Only the four active 0.7 views can be projected.
        if set.mask() & View::Ocr.bit() != 0 {
            return None;
        }
        let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        let mut mask = 0u8;
        for view in [View::Text, View::Struct, View::Layout, View::Code] {
            if let Some(input) = set.get(view) {
                let projected = self.project(view, input)?;
                vectors[view.index()] = Some(projected);
                mask |= view.bit();
            }
        }
        if mask == 0 {
            return None;
        }
        let mut out = ProjectedViewSet {
            mask,
            vectors,
            fused: None,
        };
        let fused = self.fuse_projected(&out);
        out = out.with_fused(fused);
        Some(out)
    }

    /// Learned masked-softmax fused vector of a projected view set (unit D=512).
    #[must_use]
    pub fn fuse_projected(&self, set: &ProjectedViewSet) -> Option<Arc<[f32]>> {
        let logits = self.fusion_logits()?;
        let weights = masked_softmax(logits, set.mask)?;
        let mut acc = [0.0f64; COMMON_DIM];
        for view in View::ALL {
            if set.mask & view.bit() == 0 {
                continue;
            }
            let w = weights[view.index()];
            let vec = set.get(view)?;
            if vec.len() != COMMON_DIM {
                return None;
            }
            for (slot, &x) in acc.iter_mut().zip(vec) {
                *slot += w * f64::from(x);
            }
        }
        unit_f32(&acc)
    }

    /// Semantic-alternative learned scan (`similarity.v3`).
    ///
    /// # Errors
    /// [`ContentError::Cancelled`] or [`ContentError::TooManyNodes`].
    #[allow(clippy::too_many_arguments)]
    pub fn semantic_alternative(
        &self,
        query_index: u32,
        views: &[Option<ProjectedViewSet>],
        eligible: &dyn Fn(usize) -> bool,
        phi_q16: &dyn Fn(usize) -> u16,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<SemanticAlt>, ContentError> {
        semantic_alternative_learned(self, query_index, views, eligible, phi_q16, cancel)
    }
}

fn require_dims<'a>(
    pack: &'a WeightPack,
    id: &str,
    dims: &[u32],
) -> Result<&'a crate::weights::AlignedF32, WeightsError> {
    let tensor = pack.require_tensor(id)?;
    let spec = pack
        .header()
        .tensors
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| WeightsError::MissingTensor(id.to_owned()))?;
    let want: usize = dims.iter().map(|&d| d as usize).product();
    if spec.dims != dims || tensor.len() != want {
        return Err(WeightsError::InvalidTensor(id.to_owned()));
    }
    Ok(tensor)
}

/// Fixed linear projection `y_i = sum_j W_ij x_j + b_i` with f64 accumulation and f32 output.
/// Matches the Python reference `eq2_1_fixed_projection`.
#[must_use]
pub fn fixed_projection(
    vector: &[f32],
    matrix: &[f32],
    out_dim: usize,
    in_dim: usize,
    bias: Option<&[f32]>,
) -> Option<Vec<f32>> {
    if in_dim == 0 || out_dim == 0 || vector.len() != in_dim {
        return None;
    }
    if matrix.len() != out_dim.checked_mul(in_dim)? {
        return None;
    }
    if bias.is_some_and(|b| b.len() != out_dim) {
        return None;
    }
    if vector.iter().any(|x| !x.is_finite())
        || matrix.iter().any(|x| !x.is_finite())
        || bias.is_some_and(|b| b.iter().any(|x| !x.is_finite()))
    {
        return None;
    }
    let mut out = Vec::with_capacity(out_dim);
    for i in 0..out_dim {
        let row = &matrix[i * in_dim..(i + 1) * in_dim];
        let mut total = 0.0f64;
        for (w, &x) in row.iter().zip(vector) {
            total += f64::from(*w) * f64::from(x);
        }
        if let Some(b) = bias {
            total += f64::from(b[i]);
        }
        out.push(total as f32);
    }
    Some(out)
}

/// Explicit-mask modal softmax over the five views, computed in f64 with max-shift stability.
/// Absent views are exactly zero; empty/invalid masks or non-finite present logits fail closed.
/// Matches the Python reference `eq2_2_masked_softmax`.
#[must_use]
pub fn masked_softmax(logits: &[f32; VIEW_COUNT], mask: u8) -> Option<[f64; VIEW_COUNT]> {
    if mask == 0 || mask & !crate::views::ALL_VIEWS_MASK != 0 {
        return None;
    }
    let mut present = [0usize; VIEW_COUNT];
    let mut n = 0usize;
    let mut hi = f64::NEG_INFINITY;
    for view in View::ALL {
        if mask & view.bit() != 0 {
            let v = f64::from(logits[view.index()]);
            if !v.is_finite() {
                return None;
            }
            present[n] = view.index();
            n += 1;
            hi = hi.max(v);
        }
    }
    if n == 0 || !hi.is_finite() {
        return None;
    }
    let mut exps = [0.0f64; VIEW_COUNT];
    let mut sum = 0.0f64;
    for &idx in &present[..n] {
        let e = deterministic_exp_f64(f64::from(logits[idx]) - hi);
        exps[idx] = e;
        sum += e;
    }
    if sum <= 0.0 || !sum.is_finite() {
        return None;
    }
    let mut weights = [0.0f64; VIEW_COUNT];
    for &idx in &present[..n] {
        weights[idx] = exps[idx] / sum;
    }
    Some(weights)
}

/// Fixed-matrix one-step attention residual update matching the Python reference
/// `eq3_2_fixed_matrix_attention`. `weights` are renormalised in fixed order; `matrix` is a
/// row-major square `dim × dim` transform applied to each neighbour (identity when `None`).
#[must_use]
pub fn fixed_matrix_attention(
    vector: &[f32],
    neighbours: &[&[f32]],
    weights: &[f64],
    beta_milli: u16,
    matrix: Option<&[f32]>,
    residual: bool,
) -> Option<Vec<f32>> {
    if vector.is_empty() || neighbours.len() != weights.len() || beta_milli > 1000 {
        return None;
    }
    if weights.iter().any(|w| !w.is_finite() || *w < 0.0) || vector.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let total: f64 = weights.iter().sum();
    if total <= 0.0 || !total.is_finite() {
        return None;
    }
    let dim = vector.len();
    let mut projected: Vec<Vec<f32>> = Vec::with_capacity(neighbours.len());
    for nb in neighbours {
        if nb.len() != dim || nb.iter().any(|x| !x.is_finite()) {
            return None;
        }
        let p = match matrix {
            Some(m) => fixed_projection(nb, m, dim, dim, None)?,
            None => nb.to_vec(),
        };
        projected.push(p);
    }
    let mut hhat = vec![0.0f64; dim];
    for (w, proj) in weights.iter().zip(&projected) {
        let alpha = *w / total;
        for (dst, &x) in hhat.iter_mut().zip(proj) {
            *dst += alpha * f64::from(x);
        }
    }
    let coef = f64::from(beta_milli) / 1000.0;
    let mut res = vec![0.0f64; dim];
    for j in 0..dim {
        let base = if residual { f64::from(vector[j]) } else { 0.0 };
        res[j] = base + coef * hhat[j];
    }
    let mut sum_sq = 0.0f64;
    for x in &res {
        sum_sq += x * x;
    }
    let norm = sum_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some(res.iter().map(|x| (x / norm) as f32).collect())
}

fn layer_norm(input: &[f32], gamma: &[f32], beta: &[f32]) -> Option<Vec<f32>> {
    let n = input.len();
    if n == 0 || gamma.len() != n || beta.len() != n {
        return None;
    }
    if input.iter().any(|x| !x.is_finite())
        || gamma.iter().any(|x| !x.is_finite())
        || beta.iter().any(|x| !x.is_finite())
    {
        return None;
    }
    let mut sum = 0.0f64;
    for &x in input {
        sum += f64::from(x);
    }
    let mean = sum / n as f64;
    let mut var = 0.0f64;
    for &x in input {
        let d = f64::from(x) - mean;
        var += d * d;
    }
    let inv = 1.0 / (var / n as f64 + LN_EPS).sqrt();
    if !inv.is_finite() {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let norm = (f64::from(input[i]) - mean) * inv;
        out.push((norm * f64::from(gamma[i]) + f64::from(beta[i])) as f32);
    }
    Some(out)
}

fn unit_f32(values: &[f64]) -> Option<Arc<[f32]>> {
    let mut sum_sq = 0.0f64;
    for &x in values {
        if !x.is_finite() {
            return None;
        }
        sum_sq += x * x;
    }
    let norm = sum_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some(
        values
            .iter()
            .map(|&x| (x / norm) as f32)
            .collect::<Vec<f32>>()
            .into(),
    )
}

fn project_view(op: &LearnedOperators, view: View, input: &[f32]) -> Option<Arc<[f32]>> {
    if matches!(view, View::Ocr) {
        return None;
    }
    let name = view.name();
    let dim = view.dim();
    if input.len() != dim || input.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let pack = &op.pack;
    let w = pack.tensor(&format!("projection.W.{name}"))?.as_slice();
    let b = pack.tensor(&format!("projection.b.{name}"))?.as_slice();
    let gamma = pack.tensor(&format!("layernorm.gamma.{name}"))?.as_slice();
    let beta = pack.tensor(&format!("layernorm.beta.{name}"))?.as_slice();
    let projected = fixed_projection(input, w, PROJ_OUT, dim, Some(b))?;
    let normed = layer_norm(&projected, gamma, beta)?;
    let values: Vec<f64> = normed.iter().map(|&x| f64::from(x)).collect();
    unit_f32(&values)
}

/// Learned fusion of a projected view set.
#[must_use]
pub fn learned_fuse(op: &LearnedOperators, set: &ProjectedViewSet) -> Option<Arc<[f32]>> {
    op.fuse_projected(set)
}

/// Learned mask ceiling `sum_{m in A∩B} sqrt(w_A,m * w_B,m)` for fusion logits.
/// Returns `None` for invalid/disjoint masks or non-finite logits.
#[must_use]
pub fn learned_mask_ceiling(logits: &[f32; VIEW_COUNT], mask_a: u8, mask_b: u8) -> Option<f64> {
    let wa = masked_softmax(logits, mask_a)?;
    let wb = masked_softmax(logits, mask_b)?;
    let inter = mask_a & mask_b;
    if inter == 0 {
        return None;
    }
    let mut sum = 0.0f64;
    for view in View::ALL {
        if inter & view.bit() != 0 {
            sum += (wa[view.index()] * wb[view.index()]).sqrt();
        }
    }
    Some(sum.clamp(0.0, 1.0))
}

/// `similarity.v3` mask-ceiling-scaled fused threshold for learned logits.
#[must_use]
pub fn learned_effective_tau_q16(
    tau_base: u16,
    mask_a: u8,
    mask_b: u8,
    logits: &[f32; VIEW_COUNT],
) -> Option<u16> {
    let mcap = learned_mask_ceiling(logits, mask_a, mask_b)?;
    let scaled = f64::from(tau_base) * mcap.clamp(0.0, 1.0);
    let rounded = (scaled + 0.5).floor();
    if rounded <= 0.0 {
        Some(0)
    } else if rounded >= 65_535.0 {
        Some(65_535)
    } else {
        Some(rounded as u16)
    }
}

/// Cached mask thresholds: query softmax is computed once and each distinct candidate mask is
/// evaluated once per query (at most 32 entries), avoiding repeated libm-free exp work.
struct MaskTauCache {
    logits: [f32; VIEW_COUNT],
    q_mask: u8,
    q_weights: [f64; VIEW_COUNT],
    cache: [Option<u16>; 32],
}

impl MaskTauCache {
    fn new(logits: &[f32; VIEW_COUNT], q_mask: u8) -> Option<Self> {
        let q_weights = masked_softmax(logits, q_mask)?;
        Some(Self {
            logits: *logits,
            q_mask,
            q_weights,
            cache: [None; 32],
        })
    }

    fn tau(&mut self, tau_base: u16, mask: u8) -> Option<u16> {
        if mask == 0 || mask & !crate::views::ALL_VIEWS_MASK != 0 {
            return None;
        }
        let slot = usize::from(mask);
        if let Some(value) = self.cache[slot] {
            return Some(value);
        }
        let weights = masked_softmax(&self.logits, mask)?;
        let inter = self.q_mask & mask;
        if inter == 0 {
            return None;
        }
        let mut mcap = 0.0f64;
        for view in View::ALL {
            if inter & view.bit() != 0 {
                let idx = view.index();
                mcap += (self.q_weights[idx] * weights[idx]).sqrt();
            }
        }
        let scaled = f64::from(tau_base) * mcap.clamp(0.0, 1.0);
        let rounded = (scaled + 0.5).floor();
        let value = if rounded <= 0.0 {
            0
        } else if rounded >= 65_535.0 {
            65_535
        } else {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                rounded as u16
            }
        };
        self.cache[slot] = Some(value);
        Some(value)
    }
}

/// Projected vectors are unit-normalised once at projection/enrichment time, so a fixed-order
/// dot product is the cosine without allocating normalised copies on every candidate.
fn cosine_q16(a: &[f32], b: &[f32]) -> u16 {
    q16_from_cosine(f64::from(vector_dot(a, b)))
}

fn learned_enrich(
    op: &LearnedOperators,
    query_index: Option<u32>,
    q: &ProjectedViewSet,
    neighbours: &[(u32, &ProjectedViewSet, u16)],
    cancel: &dyn Fn() -> bool,
) -> Result<LearnedEnriched, ContentError> {
    let Some(q_fused) = q.fused() else {
        return Err(ContentError::InvalidEnrich);
    };
    let mut inferred_mask = 0u8;
    let mut inferred_views: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let mut residuals: Vec<(View, Vec<f64>)> = Vec::new();
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if q.contains(view) {
            continue;
        }
        let beta = op.enrich_beta_milli(view);
        if beta == 0 {
            continue;
        }
        let mut selected: Vec<(u32, &[f32], u16)> = Vec::new();
        for &(idx, nviews, cos) in neighbours {
            if Some(idx) == query_index || cos == 0 || !nviews.contains(view) {
                continue;
            }
            let Some(vec) = nviews.get(view) else {
                continue;
            };
            selected.push((idx, vec, cos));
        }
        if selected.is_empty() {
            continue;
        }
        let mut projected: Vec<(u32, Vec<f32>, u16)> = Vec::with_capacity(selected.len());
        for (idx, vec, cos) in selected {
            if cancel() {
                return Err(ContentError::Cancelled);
            }
            let proj = match op.attention(view) {
                Some((_w, _a)) => {
                    let w = op
                        .pack
                        .tensor(&format!("attention.W.{}", view.name()))
                        .ok_or(ContentError::InvalidEnrich)?
                        .as_slice();
                    fixed_projection(vec, w, PROJ_OUT, PROJ_OUT, None)
                        .ok_or(ContentError::InvalidEnrich)?
                }
                None => vec.to_vec(),
            };
            projected.push((idx, proj, cos));
        }
        let weights: Vec<f64> = if let Some((_w, a)) = op.attention(view) {
            let mut scores = Vec::with_capacity(projected.len());
            for (_, proj, _) in &projected {
                if proj.len() != PROJ_OUT {
                    return Err(ContentError::InvalidEnrich);
                }
                let mut dot = 0.0f64;
                for (av, &pv) in a.iter().zip(proj) {
                    dot += f64::from(*av) * f64::from(pv);
                }
                let lk = if dot >= 0.0 { dot } else { LEAKY_SLOPE * dot };
                scores.push(deterministic_exp_f64(lk.max(0.0)));
            }
            let sum: f64 = scores.iter().sum();
            if sum > 0.0 && sum.is_finite() {
                scores.into_iter().map(|s| s / sum).collect()
            } else {
                let sum_cos: f64 = projected.iter().map(|(_, _, c)| f64::from(*c)).sum();
                if sum_cos <= 0.0 {
                    continue;
                }
                projected
                    .iter()
                    .map(|(_, _, c)| f64::from(*c) / sum_cos)
                    .collect()
            }
        } else {
            let sum_cos: f64 = projected.iter().map(|(_, _, c)| f64::from(*c)).sum();
            if sum_cos <= 0.0 {
                continue;
            }
            projected
                .iter()
                .map(|(_, _, c)| f64::from(*c) / sum_cos)
                .collect()
        };
        let mut hhat = vec![0.0f64; PROJ_OUT];
        for (alpha, (_, proj, _)) in weights.iter().zip(&projected) {
            if proj.len() != PROJ_OUT {
                return Err(ContentError::InvalidEnrich);
            }
            for (dst, &x) in hhat.iter_mut().zip(proj) {
                *dst += *alpha * f64::from(x);
            }
        }
        let norm = hhat.iter().map(|x| x * x).sum::<f64>().sqrt();
        if norm == 0.0 || !norm.is_finite() {
            continue;
        }
        let unit: Arc<[f32]> = hhat
            .iter()
            .map(|&x| (x / norm) as f32)
            .collect::<Vec<f32>>()
            .into();
        inferred_mask |= view.bit();
        inferred_views[view.index()] = Some(unit);
        residuals.push((view, hhat));
    }
    if inferred_mask == 0 {
        return Ok(LearnedEnriched {
            fused: q_fused.to_vec().into(),
            inferred_mask: 0,
            inferred_views: Default::default(),
        });
    }
    let mut res = vec![0.0f64; PROJ_OUT];
    for (slot, &x) in res.iter_mut().zip(q_fused) {
        *slot = f64::from(x);
    }
    for (view, hhat) in &residuals {
        let beta = f64::from(op.enrich_beta_milli(*view)) / 1000.0;
        for j in 0..PROJ_OUT {
            res[j] += beta * hhat[j];
        }
    }
    let fused = unit_f32(&res).ok_or(ContentError::InvalidEnrich)?;
    Ok(LearnedEnriched {
        fused,
        inferred_mask,
        inferred_views,
    })
}

/// Learned Related v2 ranking over projected views with `similarity.v3` calibration, learned
/// fusion/enrichment and learned RRF list weights.
///
/// # Errors
/// [`ContentError::TooManyNodes`], [`ContentError::Cancelled`], [`ContentError::InvalidRanking`]
/// or enrichment errors.
#[allow(clippy::too_many_arguments)]
pub fn rank_related_v2_learned(
    op: &LearnedOperators,
    query_index: Option<u32>,
    query: &ProjectedViewSet,
    candidates: &[Option<ProjectedViewSet>],
    excluded: &dyn Fn(usize) -> bool,
    graph_order: &[u32],
    partial: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<RelatedRanking, ContentError> {
    if cancel() {
        return Err(ContentError::Cancelled);
    }
    let Some(sim) = op.similarity_row(crate::similarity::SpaceId::Fusion) else {
        return Err(ContentError::Uncalibrated(
            crate::similarity::SpaceId::Fusion,
        ));
    };
    let logits = op.fusion_logits().ok_or(ContentError::InvalidRanking)?;
    if candidates.len() > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    let Some(q_fused) = query.fused() else {
        return Err(ContentError::InvalidRanking);
    };
    let mut tau_cache =
        MaskTauCache::new(logits, query.mask()).ok_or(ContentError::InvalidRanking)?;
    let mut allowed: Vec<usize> = Vec::new();
    let mut allowed_flags = vec![false; candidates.len()];
    for (i, candidate) in candidates.iter().enumerate() {
        if candidate.is_none() {
            continue;
        }
        if let Ok(idx) = u32::try_from(i)
            && Some(idx) == query_index
        {
            continue;
        }
        if excluded(i) {
            continue;
        }
        allowed.push(i);
        allowed_flags[i] = true;
    }
    // Learned fused kNN threshold and optional one-step enrichment.
    let mut neighbours: Vec<(u32, u16)> = Vec::new();
    let mut checks = 0usize;
    for &i in &allowed {
        checks += 1;
        if checks >= 128 {
            checks = 0;
            if cancel() {
                return Err(ContentError::Cancelled);
            }
        }
        let Some(candidate) = candidates[i].as_ref() else {
            continue;
        };
        let Some(cfused) = candidate.fused() else {
            continue;
        };
        let Some(eff) = tau_cache.tau(sim.tau_q16, candidate.mask()) else {
            continue;
        };
        let score = cosine_q16(q_fused, cfused);
        if score < eff {
            continue;
        }
        let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        neighbours.push((idx, score));
    }
    neighbours.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    neighbours.truncate(usize::from(sim.kmax));
    let mut inferred_mask = 0u8;
    let mut q_aug: Option<Arc<[f32]>> = None;
    let mut inferred_views: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    if !neighbours.is_empty() {
        let mut refs: Vec<(u32, &ProjectedViewSet, u16)> = Vec::with_capacity(neighbours.len());
        for &(idx, cos) in &neighbours {
            if let Some(Some(candidate)) = candidates.get(idx as usize) {
                refs.push((idx, candidate, cos));
            }
        }
        if !refs.is_empty() {
            let enriched = learned_enrich(op, query_index, query, &refs, cancel)?;
            inferred_mask = enriched.inferred_mask();
            if inferred_mask != 0 {
                q_aug = Some(Arc::clone(&enriched.fused));
                inferred_views = enriched.inferred_views;
            }
        }
    }
    let effective_q = q_aug.as_deref().unwrap_or(q_fused);
    let mut lists: Vec<(f64, Vec<u32>)> = Vec::new();
    // 1. Learned fused list over every allowed candidate.
    let mut fused_scored: Vec<(u16, u32)> = Vec::with_capacity(allowed.len());
    for &i in &allowed {
        let Some(candidate) = candidates[i].as_ref() else {
            continue;
        };
        let Some(cfused) = candidate.fused() else {
            continue;
        };
        let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        fused_scored.push((cosine_q16(effective_q, cfused), idx));
    }
    fused_scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    lists.push((
        op.rrf_weights()[0],
        fused_scored.into_iter().map(|(_, idx)| idx).collect(),
    ));
    // 2. Per-view learned projected cosine lists for observed/inferred query views.
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        let qvec = if query.contains(view) {
            query.get(view)
        } else {
            inferred_views[view.index()].as_deref()
        };
        let Some(qvec) = qvec else {
            continue;
        };
        let mut scored: Vec<(f32, u32)> = Vec::new();
        for &i in &allowed {
            let Some(candidate) = candidates[i].as_ref() else {
                continue;
            };
            let Some(cvec) = candidate.get(view) else {
                continue;
            };
            let score = vector_dot(qvec, cvec);
            let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
            scored.push((score, idx));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        lists.push((
            op.rrf_weights()[1 + view.index()],
            scored.into_iter().map(|(_, idx)| idx).collect(),
        ));
    }
    // 3. Graph proximity list filtered to allowed candidates, first occurrence.
    let mut graph_list: Vec<u32> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for &idx in graph_order {
        if allowed_flags
            .get(usize::try_from(idx).unwrap_or(usize::MAX))
            .copied()
            .unwrap_or(false)
            && seen.insert(idx)
        {
            graph_list.push(idx);
        }
    }
    if !graph_list.is_empty() {
        lists.push((op.rrf_weights()[5], graph_list));
    }
    let mut scores = vec![0.0f64; candidates.len()];
    for (weight, ranking) in &lists {
        for (rank0, &idx) in ranking.iter().enumerate() {
            let rank = (rank0 + 1) as f64;
            let contribution = weight / (f64::from(RRF_K) + rank);
            if let Some(slot) = usize::try_from(idx).ok().and_then(|i| scores.get_mut(i)) {
                *slot += contribution;
            }
        }
    }
    let mut ordered: Vec<(u32, f64)> = Vec::with_capacity(allowed.len());
    for &i in &allowed {
        let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        ordered.push((idx, scores[i]));
    }
    ordered.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(RelatedRanking {
        indices: ordered.into_iter().map(|(idx, _)| idx).collect(),
        inferred_mask,
        partial,
        params_version: op.rank_version(),
    })
}

/// Learned one-content-hop semantic alternative (`similarity.v3` calibrated fused scan).
///
/// # Errors
/// [`ContentError::TooManyNodes`], [`ContentError::Cancelled`] or [`ContentError::InvalidParams`].
#[allow(clippy::too_many_arguments)]
pub fn semantic_alternative_learned(
    op: &LearnedOperators,
    query_index: u32,
    views: &[Option<ProjectedViewSet>],
    eligible: &dyn Fn(usize) -> bool,
    phi_q16: &dyn Fn(usize) -> u16,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<SemanticAlt>, ContentError> {
    if views.len() > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    let Some(sim) = op.similarity_row(crate::similarity::SpaceId::Fusion) else {
        return Ok(None);
    };
    let logits = op.fusion_logits().ok_or(ContentError::InvalidParams)?;
    let Some(q_view) = usize::try_from(query_index)
        .ok()
        .and_then(|i| views.get(i))
        .and_then(Option::as_ref)
    else {
        return Ok(None);
    };
    let Some(q_fused) = q_view.fused() else {
        return Ok(None);
    };
    let mut tau_cache =
        MaskTauCache::new(logits, q_view.mask()).ok_or(ContentError::InvalidParams)?;
    if cancel() {
        return Err(ContentError::Cancelled);
    }
    let mut admitted: Vec<(u32, u16, u16)> = Vec::new();
    let mut checks = 0usize;
    for (i, candidate) in views.iter().enumerate() {
        checks += 1;
        if checks >= 128 {
            checks = 0;
            if cancel() {
                return Err(ContentError::Cancelled);
            }
        }
        let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        if idx == query_index || !eligible(i) {
            continue;
        }
        let Some(candidate) = candidate.as_ref() else {
            continue;
        };
        let Some(cfused) = candidate.fused() else {
            continue;
        };
        let Some(eff) = tau_cache.tau(sim.tau_q16, candidate.mask()) else {
            continue;
        };
        let score = cosine_q16(q_fused, cfused);
        if score < eff {
            continue;
        }
        admitted.push((idx, score, phi_q16(i)));
    }
    if admitted.is_empty() {
        return Ok(None);
    }
    admitted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let kmax = usize::from(sim.kmax);
    let mut inferred_mask = 0u8;
    let mut q_aug: Option<Arc<[f32]>> = None;
    let mut refs: Vec<(u32, &ProjectedViewSet, u16)> = Vec::with_capacity(kmax.min(admitted.len()));
    for &(idx, score, _) in admitted.iter().take(kmax) {
        if let Some(Some(candidate)) = views.get(idx as usize) {
            refs.push((idx, candidate, score));
        }
    }
    if !refs.is_empty() {
        let enriched = learned_enrich(op, Some(query_index), q_view, &refs, cancel)?;
        inferred_mask = enriched.inferred_mask();
        if inferred_mask != 0 {
            q_aug = Some(Arc::clone(&enriched.fused));
        }
    }
    let effective_q = q_aug.as_deref().unwrap_or(q_fused);
    let mut best: Option<(u32, u16, u16)> = None;
    for (i, candidate) in views.iter().enumerate() {
        checks += 1;
        if checks >= 128 {
            checks = 0;
            if cancel() {
                return Err(ContentError::Cancelled);
            }
        }
        let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        if idx == query_index || !eligible(i) {
            continue;
        }
        let Some(candidate) = candidate.as_ref() else {
            continue;
        };
        let Some(cfused) = candidate.fused() else {
            continue;
        };
        let Some(eff) = tau_cache.tau(sim.tau_q16, candidate.mask()) else {
            continue;
        };
        let score = cosine_q16(effective_q, cfused);
        if score < eff {
            continue;
        }
        let candidate_best = (idx, score, phi_q16(i));
        if best.is_none_or(|cur| learned_better(candidate_best, cur)) {
            best = Some(candidate_best);
        }
    }
    let Some(best) = best else {
        return Ok(None);
    };
    Ok(Some(SemanticAlt {
        target: best.0,
        kind: SemanticAltKind::ContentSimilar,
        hops: 1,
        score_q16: best.1,
        inferred_mask,
    }))
}

fn learned_better(candidate: (u32, u16, u16), current: (u32, u16, u16)) -> bool {
    candidate.1 > current.1
        || (candidate.1 == current.1
            && (candidate.2 > current.2 || (candidate.2 == current.2 && candidate.0 < current.0)))
}
