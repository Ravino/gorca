// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed-form one-step modality-separated enrichment (`enrich.v1`, ADR-0037 §3.5,
//! Proposition E).
//!
//! `W_m = I`, cosine attention over neighbours present in the missing view only, attention
//! renormalised over that modality (fixes D-3), self excluded (D-2), residual unit augmentation.
//! `inferred_mask` is provenance only: inferred vectors are never stored as base views and never
//! feed truth.

use std::fmt;
use std::sync::Arc;

use crate::error::ContentError;
use crate::views::{BLOCK, BLOCK_DIMS, COMMON_DIM, VIEW_COUNT, View, ViewSet};

/// Version of the enrichment parameter table.
pub const ENRICH_VERSION: &str = "enrich.v1";
/// Uniform provisional beta priors (Text/Struct/Layout/Code/Ocr in per-mille).
pub const DEFAULT_BETA_MILLI: [u16; VIEW_COUNT] = [250, 250, 250, 250, 0];

/// Enrichment parameters: one hop, modality weights per-mille.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EnrichParams {
    /// Table version.
    pub version: &'static str,
    /// Per-view augmentation weights in per-mille (`0..=1000`); zero disables a view.
    pub beta_milli: [u16; VIEW_COUNT],
    /// Supported hop count (only 1 in 0.7).
    pub max_hops: u8,
}

impl EnrichParams {
    /// `enrich.v1` uniform 0.25 beta for the four active views.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            version: ENRICH_VERSION,
            beta_milli: DEFAULT_BETA_MILLI,
            max_hops: 1,
        }
    }
}

impl Default for EnrichParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// Enriched query result. `vector` is `q_v^aug` (or an exact copy of `q_v` when nothing was
/// inferred); `inferred_vectors[m]` is `unit(h_hat_m)` for inferred views.
#[derive(Clone)]
pub struct Enriched {
    vector: Arc<[f32]>,
    inferred_mask: u8,
    inferred_vectors: [Option<Arc<[f32]>>; VIEW_COUNT],
}

impl fmt::Debug for Enriched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Enriched")
            .field("inferred_mask", &self.inferred_mask)
            .field("vector_len", &self.vector.len())
            .finish_non_exhaustive()
    }
}

impl Enriched {
    /// Enriched fused query vector D=512.
    #[must_use]
    pub fn vector(&self) -> &[f32] {
        &self.vector
    }

    /// Arc clone of the enriched fused vector.
    #[must_use]
    pub fn vector_arc(&self) -> Arc<[f32]> {
        Arc::clone(&self.vector)
    }

    /// Provenance bits of views inferred from neighbours.
    #[must_use]
    pub const fn inferred_mask(&self) -> u8 {
        self.inferred_mask
    }

    /// Unit direction of the inferred view `view`, if it was inferred.
    #[must_use]
    pub fn inferred_view(&self, view: View) -> Option<&[f32]> {
        self.inferred_vectors[view.index()].as_deref()
    }

    /// Arc clone of an inferred unit view vector.
    #[must_use]
    pub fn inferred_view_arc(&self, view: View) -> Option<Arc<[f32]>> {
        self.inferred_vectors[view.index()].clone()
    }
}

#[allow(clippy::cast_possible_truncation)] // f32 storage is the ADR-0002 VI-4 format
fn unit_f64_to_f32(values: &[f64]) -> Option<Arc<[f32]>> {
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

/// Closed-form one-step enrichment of a query.
///
/// `neighbours` are `(node_index, neighbour_views, cos_q16(q, neighbour))` in deterministic
/// neighbour order (cosine descending, index ascending). `fused_q` is the query's fused D=512
/// vector (`fusion.v1`). `query_index` is skipped when present (self-exclusion, D-2). A
/// missing view `m` is inferred only from neighbours that have `m` with positive attention;
/// alpha is renormalised over those neighbours. When no view is inferred the result vector is
/// an exact copy of `fused_q` and `inferred_mask == 0`.
///
/// # Errors
/// [`ContentError::UnsupportedHops`], [`ContentError::InvalidEnrich`] or
/// [`ContentError::InvalidVector`] on invalid input.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub fn enrich(
    query_index: Option<u32>,
    q: &ViewSet,
    fused_q: &[f32],
    neighbours: &[(u32, &ViewSet, u16)],
    p: &EnrichParams,
) -> Result<Enriched, ContentError> {
    if p.max_hops != 1 {
        return Err(ContentError::UnsupportedHops);
    }
    if p.beta_milli.iter().any(|&b| b > 1000) {
        return Err(ContentError::InvalidEnrich);
    }
    if fused_q.len() != COMMON_DIM || fused_q.iter().any(|x| !x.is_finite()) {
        return Err(ContentError::InvalidEnrich);
    }
    let mut h_hats: [Option<Vec<f64>>; VIEW_COUNT] = Default::default();
    let mut inferred_mask = 0u8;
    for view in View::ALL {
        if q.contains(view) {
            continue;
        }
        let beta = p.beta_milli[view.index()];
        if beta == 0 {
            continue;
        }
        let mut selected: Vec<(u32, &[f32], f64)> = Vec::new();
        for &(idx, nviews, cos) in neighbours {
            if Some(idx) == query_index || cos == 0 {
                continue;
            }
            if !nviews.contains(view) {
                continue;
            }
            let Some(vec) = nviews.get(view) else {
                continue;
            };
            selected.push((idx, vec, f64::from(cos)));
        }
        if selected.is_empty() {
            continue;
        }
        let sum_a: f64 = selected.iter().map(|(_, _, c)| *c).sum();
        if sum_a <= 0.0 || !sum_a.is_finite() {
            continue;
        }
        let dim = BLOCK_DIMS[view.index()];
        let mut hhat = vec![0.0f64; dim];
        for &(_, vec, c) in &selected {
            let alpha = c / sum_a;
            if vec.len() != dim {
                return Err(ContentError::InvalidVector(view));
            }
            for (j, &x) in vec.iter().enumerate() {
                hhat[j] += alpha * f64::from(x);
            }
        }
        let mut sum_sq = 0.0f64;
        for &x in &hhat {
            sum_sq += x * x;
        }
        if sum_sq <= 0.0 || !sum_sq.is_finite() {
            continue;
        }
        inferred_mask |= view.bit();
        h_hats[view.index()] = Some(hhat);
    }
    if inferred_mask == 0 {
        return Ok(Enriched {
            vector: fused_q.to_vec().into(),
            inferred_mask: 0,
            inferred_vectors: Default::default(),
        });
    }
    let mut res = [0.0f64; COMMON_DIM];
    for (slot, &x) in res.iter_mut().zip(fused_q.iter()) {
        *slot = f64::from(x);
    }
    let mut inferred_vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    for view in View::ALL {
        let Some(hhat) = h_hats[view.index()].as_ref() else {
            continue;
        };
        let (off, dim) = BLOCK[view.index()];
        let coef = f64::from(p.beta_milli[view.index()]) / 1000.0;
        for j in 0..dim {
            res[off + j] += coef * hhat[j];
        }
        // The per-view effective direction is unit_f32 of h_hat (f32 stored first, norm f64).
        let rounded: Vec<f32> = hhat.iter().map(|&x| x as f32).collect();
        let mut sum_sq = 0.0f64;
        for &x in &rounded {
            let xf = f64::from(x);
            sum_sq += xf * xf;
        }
        let norm = sum_sq.sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return Err(ContentError::InvalidEnrich);
        }
        let unit: Arc<[f32]> = rounded
            .iter()
            .map(|&x| (f64::from(x) / norm) as f32)
            .collect::<Vec<f32>>()
            .into();
        inferred_vectors[view.index()] = Some(unit);
    }
    let vector = unit_f64_to_f32(&res).ok_or(ContentError::InvalidEnrich)?;
    Ok(Enriched {
        vector,
        inferred_mask,
        inferred_vectors,
    })
}
