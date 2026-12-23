// SPDX-License-Identifier: GPL-3.0-or-later
//! Asymmetric degraded-query Related v2 ranking (`related.v2`, ADR-0037 §3.6).
//!
//! The query may carry any non-empty subset of views; candidates carry their observed views.
//! Ranking fuses, in fixed order, the fused cosine list (over effective query views including
//! enrichment), per-view cosine lists for effective query views, and an optional caller-built
//! UI graph proximity list, using weighted reciprocal rank fusion. No fused index is stored:
//! fused cosines use the block formula and the allocation-free materialized candidate path.
//! Fused kNN/enrichment uses the mask-ceiling-scaled threshold (`similarity.v2`, §3.4.1).
//! Scores are never exported or spoken.

use std::collections::BTreeSet;

use crate::enrich::{EnrichParams, Enriched, enrich};
use crate::error::ContentError;
use crate::fusion::{
    FuseParams, PreparedFusedQuery, PreparedMaterializedQuery, canonical_cosine_prepared, fuse,
    materialized_fused_cos_q16, unit_into_slice,
};
use crate::similarity::{SimilarityTable, SpaceId, knn_fused};
use crate::views::{COMMON_DIM, View, ViewSet};

/// Version of the Related v2 RRF table.
pub const RELATED_V2_VERSION: &str = "related.v2";
/// Reciprocal rank fusion constant K.
pub const RRF_K: u16 = 60;
/// Proposed `related.v2` weights per-mille: fused, text, struct, layout, code, graph.
pub const RELATED_V2_WEIGHTS_MILLI: [u16; 6] = [1000, 500, 300, 300, 300, 250];

/// Versioned ranking parameters.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RelatedV2Params {
    /// Table version (`related.v2`).
    pub version: &'static str,
    /// RRF constant K.
    pub rrf_k: u16,
    /// List weights `[fused, text, struct, layout, code, graph]` in per-mille.
    pub weights_milli: [u16; 6],
}

impl RelatedV2Params {
    /// Proposed `related.v2` defaults.
    #[must_use]
    pub const fn v2() -> Self {
        Self {
            version: RELATED_V2_VERSION,
            rrf_k: RRF_K,
            weights_milli: RELATED_V2_WEIGHTS_MILLI,
        }
    }
}

impl Default for RelatedV2Params {
    fn default() -> Self {
        Self::v2()
    }
}

/// Query/candidate inputs of the asymmetric ranking.
#[derive(Clone, Copy)]
pub struct RelatedQuery<'a> {
    /// Query node index in `candidates`, if present (excluded as self).
    pub query_index: Option<u32>,
    /// Observed query views (must be non-empty; a [`ViewSet`] is never empty).
    pub query: &'a ViewSet,
    /// Candidate nodes by node index; `None` for ineligible nodes.
    pub candidates: &'a [Option<ViewSet>],
    /// Additional exclusions (duplicate content keys, policy exclusions) by node index.
    pub excluded: &'a dyn Fn(usize) -> bool,
    /// UI-graph proximity list (<=2 hops, `psi > 0`) already ordered by the caller.
    pub graph_order: &'a [u32],
    /// Whether the underlying index is partial (store cap / truncated snapshot).
    pub partial: bool,
}

impl std::fmt::Debug for RelatedQuery<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelatedQuery")
            .field("query_index", &self.query_index)
            .field("query_mask", &self.query.mask())
            .field("candidate_count", &self.candidates.len())
            .field("graph_order_len", &self.graph_order.len())
            .field("partial", &self.partial)
            .finish()
    }
}

/// Ranked result. `indices` are node indices ordered by descending RRF score, ties ascending.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelatedRanking {
    /// Ranked node indices.
    pub indices: Vec<u32>,
    /// Inferred-view provenance for disclosure/explain; never a view of the stored node.
    pub inferred_mask: u8,
    /// Partial index disclosure flag echoed from the query.
    pub partial: bool,
    /// Ranking parameter version.
    pub params_version: &'static str,
}

fn cancel_check(counter: &mut usize, cancel: &dyn Fn() -> bool) -> Result<(), ContentError> {
    *counter += 1;
    if *counter >= 128 {
        *counter = 0;
        if cancel() {
            return Err(ContentError::Cancelled);
        }
    }
    Ok(())
}

/// One rank list recorded by the diagnostic trace (list order is preserved).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RankListTrace {
    pub(crate) name: &'static str,
    pub(crate) weight_milli: u16,
    pub(crate) indices: Vec<u32>,
}

/// Structured trace of the intermediate rank inputs for `explain` (tests/tooling only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RankTrace {
    pub(crate) query_mask: u8,
    pub(crate) neighbours: Vec<(u32, u16)>,
    pub(crate) inferred_mask: u8,
    pub(crate) lists: Vec<RankListTrace>,
}

/// Rank candidates with the asymmetric degraded-query Related v2 algorithm.
///
/// When the fused space has no calibrated `(tau_q16, kmax)` entry in `table`, kNN/enrichment are
/// disabled, `inferred_mask = 0`, and only the fused, per-view and graph lists rank candidates;
/// no threshold is guessed. Calibrated fused neighbours use `effective_tau_q16` per candidate
/// mask pair (ADR-0037 §3.4.1).
///
/// # Errors
/// [`ContentError::InvalidRanking`], [`ContentError::TooManyNodes`], [`ContentError::Cancelled`]
/// or enrichment errors.
pub fn rank_related_v2(
    q: &RelatedQuery<'_>,
    table: &SimilarityTable,
    fuse_params: &FuseParams,
    enrich_params: &EnrichParams,
    params: &RelatedV2Params,
    cancel: &dyn Fn() -> bool,
) -> Result<RelatedRanking, ContentError> {
    rank_related_v2_impl(q, table, fuse_params, enrich_params, params, cancel, None)
}

/// Diagnostic variant of [`rank_related_v2`] that also records top-k neighbours, rank lists and
/// provenance for `explain`. Not used on runtime paths.
///
/// # Errors
/// Same as [`rank_related_v2`].
pub(crate) fn rank_related_v2_trace(
    q: &RelatedQuery<'_>,
    table: &SimilarityTable,
    fuse_params: &FuseParams,
    enrich_params: &EnrichParams,
    params: &RelatedV2Params,
    cancel: &dyn Fn() -> bool,
) -> Result<(RelatedRanking, RankTrace), ContentError> {
    let mut trace = RankTrace {
        query_mask: q.query.mask(),
        neighbours: Vec::new(),
        inferred_mask: 0,
        lists: Vec::new(),
    };
    let ranking = rank_related_v2_impl(
        q,
        table,
        fuse_params,
        enrich_params,
        params,
        cancel,
        Some(&mut trace),
    )?;
    Ok((ranking, trace))
}

fn rank_related_v2_impl(
    q: &RelatedQuery<'_>,
    table: &SimilarityTable,
    fuse_params: &FuseParams,
    enrich_params: &EnrichParams,
    params: &RelatedV2Params,
    cancel: &dyn Fn() -> bool,
    mut trace: Option<&mut RankTrace>,
) -> Result<RelatedRanking, ContentError> {
    if params.version.is_empty() || params.rrf_k == 0 {
        return Err(ContentError::InvalidRanking);
    }
    if q.candidates.len() > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    let mut allowed: Vec<usize> = Vec::new();
    let mut allowed_flags = vec![false; q.candidates.len()];
    for (i, candidate) in q.candidates.iter().enumerate() {
        if candidate.is_none() {
            continue;
        }
        if let Ok(idx) = u32::try_from(i)
            && Some(idx) == q.query_index
        {
            continue;
        }
        if (q.excluded)(i) {
            continue;
        }
        allowed.push(i);
        allowed_flags[i] = true;
    }
    let mut inferred_mask = 0u8;
    let mut enriched: Option<Enriched> = None;
    let mut q_aug = None;
    if let Some(sim) = table.params(SpaceId::Fusion) {
        let filter = |i: usize| allowed_flags.get(i).copied().unwrap_or(false);
        let neighbours = knn_fused(
            q.query,
            q.candidates,
            usize::from(sim.kmax),
            sim.tau_q16,
            fuse_params,
            &filter,
            cancel,
        )?;
        if let Some(t) = trace.as_deref_mut() {
            t.neighbours = neighbours.iter().copied().collect();
        }
        if !neighbours.is_empty()
            && let Some(fused_q) = fuse(q.query, fuse_params)
        {
            let mut refs: Vec<(u32, &ViewSet, u16)> = Vec::with_capacity(neighbours.len());
            for &(idx, cos) in &neighbours {
                let slot = idx as usize;
                if let Some(Some(c)) = q.candidates.get(slot) {
                    refs.push((idx, c, cos));
                }
            }
            if !refs.is_empty() {
                let result = enrich(q.query_index, q.query, &fused_q, &refs, enrich_params)?;
                inferred_mask = result.inferred_mask();
                if inferred_mask != 0 {
                    q_aug = Some(result.vector_arc());
                }
                enriched = Some(result);
            }
        }
    }

    let mut lists: Vec<(u16, &'static str, Vec<u32>)> = Vec::new();
    let mut counter = 0usize;
    // 1. Fused list. Query normalization/scales are prepared once; candidates use their
    // precomputed stored norms. Scores are bit-identical to `fused_cos_q16` /
    // `materialized_fused_cos_q16`.
    let prepared_base = if q_aug.is_none() {
        PreparedFusedQuery::new(q.query, fuse_params)
    } else {
        None
    };
    let prepared_aug = q_aug
        .as_deref()
        .and_then(|qa| PreparedMaterializedQuery::new(qa, fuse_params));
    let mut fused_scored: Vec<(u16, u32)> = Vec::with_capacity(allowed.len());
    for &i in &allowed {
        cancel_check(&mut counter, cancel)?;
        let Some(candidate) = q.candidates[i].as_ref() else {
            continue;
        };
        let score = match q_aug.as_deref() {
            Some(qa) => prepared_aug.as_ref().map_or_else(
                || materialized_fused_cos_q16(qa, candidate, fuse_params).unwrap_or(0),
                |p| p.score_q16(candidate).unwrap_or(0),
            ),
            None => prepared_base
                .as_ref()
                .and_then(|p| p.score_q16(candidate))
                .unwrap_or(0),
        };
        let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        fused_scored.push((score, idx));
    }
    fused_scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    lists.push((
        params.weights_milli[0],
        "fused",
        fused_scored.into_iter().map(|(_, i)| i).collect(),
    ));

    // 2. Per-view lists for effective query views (observed or inferred).
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        let qvec: Option<&[f32]> = if q.query.contains(view) {
            q.query.get(view)
        } else {
            enriched.as_ref().and_then(|e| e.inferred_view(view))
        };
        let Some(qvec) = qvec else {
            continue;
        };
        // Normalise the query view once; candidates use stored norms, reproducing
        // `gorca_vector::cosine(qvec, cvec)` bit-for-bit with no per-pair allocation.
        let prepared_q = if qvec.len() <= COMMON_DIM {
            let mut q_unit = [0.0f32; COMMON_DIM];
            unit_into_slice(qvec, &mut q_unit[..qvec.len()]);
            Some(q_unit)
        } else {
            None
        };
        let qlen = qvec.len();
        let mut scored: Vec<(f32, u32)> = Vec::new();
        for &i in &allowed {
            cancel_check(&mut counter, cancel)?;
            let Some(candidate) = q.candidates[i].as_ref() else {
                continue;
            };
            let Some((cvec, cnorm)) = candidate.slot(view) else {
                continue;
            };
            let score = match prepared_q.as_ref() {
                Some(q_unit) => canonical_cosine_prepared(&q_unit[..qlen], cvec, cnorm),
                None => gorca_vector::cosine(qvec, cvec),
            };
            let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
            scored.push((score, idx));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let name = match view {
            View::Text => "text",
            View::Struct => "struct",
            View::Layout => "layout",
            View::Code => "code",
            View::Ocr => "ocr",
        };
        lists.push((
            params.weights_milli[1 + view.index()],
            name,
            scored.into_iter().map(|(_, i)| i).collect(),
        ));
    }

    // 3. Optional UI graph proximity list (filtered to the candidate set C, first occurrence).
    let mut graph_list: Vec<u32> = Vec::new();
    let mut seen: BTreeSet<u32> = BTreeSet::new();
    for &idx in q.graph_order {
        cancel_check(&mut counter, cancel)?;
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
        lists.push((params.weights_milli[5], "graph", graph_list));
    }

    // 4. Weighted RRF in fixed list order with f64 accumulation; every allowed candidate is
    // present in the fused list, so an index-addressed score table replaces a map.
    let mut scores = vec![0.0f64; q.candidates.len()];
    for (weight, _, ranking) in &lists {
        for (rank0, &idx) in ranking.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let rank = (rank0 + 1) as f64;
            let contribution = f64::from(*weight) / 1000.0 / (f64::from(params.rrf_k) + rank);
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
    if let Some(t) = trace {
        t.inferred_mask = inferred_mask;
        t.lists = lists
            .iter()
            .map(|(weight, name, indices)| RankListTrace {
                name,
                weight_milli: *weight,
                indices: indices.clone(),
            })
            .collect();
    }
    Ok(RelatedRanking {
        indices: ordered.into_iter().map(|(i, _)| i).collect(),
        inferred_mask,
        partial: q.partial,
        params_version: params.version,
    })
}
