// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure structured diagnostics for tests/tooling (ADR-0037 §4.4); never spoken or exported as
//! user-facing text. Includes fusion weights, calibrated parameters, thresholds, lazy kNN top-k
//! neighbours, enrichment provenance and Related v2 rank lists.

use crate::enrich::{EnrichParams, enrich};
use crate::error::ContentError;
use crate::fusion::{FuseParams, effective_tau_q16, weights};
use crate::rank::{
    RankListTrace, RankTrace, RelatedQuery, RelatedRanking, RelatedV2Params, rank_related_v2_trace,
};
use crate::similarity::{SimilarityParams, SimilarityTable, SpaceId, knn_fused};
use crate::views::{ALL_VIEWS_MASK, VIEW_COUNT, View, ViewSet};

/// Fusion weights of one node for `explain` and tests.
#[derive(Clone, Debug, PartialEq)]
pub struct FusionExplain {
    /// Observed view mask.
    pub mask: u8,
    /// Normalised weights in view order.
    pub weights: [f64; crate::views::VIEW_COUNT],
}

/// Explain fusion weights for `v`, or `None` when parameters are invalid for the mask.
#[must_use]
pub fn explain_fusion(v: &ViewSet, p: &FuseParams) -> Option<FusionExplain> {
    let weights = weights(v, p)?;
    Some(FusionExplain {
        mask: v.mask(),
        weights,
    })
}

/// Explain whether a similarity space is calibrated and with which parameters.
#[must_use]
pub fn explain_space(table: &SimilarityTable, space: SpaceId) -> Option<SimilarityParams> {
    table.params(space)
}

/// Effective fused threshold for every candidate view mask for one query mask and base `tau`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThresholdExplain {
    /// Query view mask.
    pub query_mask: u8,
    /// Unscaled calibrated base threshold.
    pub tau_base_q16: u16,
    /// Mask-ceiling-scaled threshold per candidate mask (`None` = invalid/disjoint mask).
    pub by_candidate_mask: [Option<u16>; 32],
}

/// Explain the mask-ceiling threshold table used by lazy fused kNN (`similarity.v2`, §3.4.1).
/// Returns `None` for an empty or non-view query mask.
#[must_use]
pub fn explain_thresholds(
    query_mask: u8,
    tau_base_q16: u16,
    p: &FuseParams,
) -> Option<ThresholdExplain> {
    if query_mask == 0 || query_mask & !ALL_VIEWS_MASK != 0 {
        return None;
    }
    let by_candidate_mask: [Option<u16>; 32] = std::array::from_fn(|m| {
        u8::try_from(m)
            .ok()
            .and_then(|mask| effective_tau_q16(tau_base_q16, query_mask, mask, p))
    });
    Some(ThresholdExplain {
        query_mask,
        tau_base_q16,
        by_candidate_mask,
    })
}

/// Calibrated lazy fused kNN explanation: parameters, thresholds and top-k neighbours.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KNeighbourExplain {
    /// Calibrated Fusion parameters used.
    pub params: SimilarityParams,
    /// Effective thresholds per candidate mask.
    pub thresholds: [Option<u16>; 32],
    /// Top-k neighbours ordered `(cos_q16 desc, index asc)`.
    pub neighbours: Vec<(u32, u16)>,
}

/// Explain lazy fused kNN top-k neighbours and thresholds. Returns `None` when the Fusion space
/// is uncalibrated (fail-closed: no guessed threshold).
///
/// # Errors
/// Propagates [`knn_fused`] failures (`InvalidParams`, `TooManyNodes`, `Cancelled`).
pub fn explain_knn(
    q: &ViewSet,
    candidates: &[Option<ViewSet>],
    table: &SimilarityTable,
    fuse: &FuseParams,
    filter: &dyn Fn(usize) -> bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<KNeighbourExplain>, ContentError> {
    let Some(params) = table.params(SpaceId::Fusion) else {
        return Ok(None);
    };
    let thresholds = explain_thresholds(q.mask(), params.tau_q16, fuse)
        .map_or([None; 32], |t| t.by_candidate_mask);
    let neighbours = knn_fused(
        q,
        candidates,
        usize::from(params.kmax),
        params.tau_q16,
        fuse,
        filter,
        cancel,
    )?;
    Ok(Some(KNeighbourExplain {
        params,
        thresholds,
        neighbours: neighbours.into_iter().collect(),
    }))
}

/// Enrichment provenance explanation. The inferred vector directions stay internal to
/// [`enrich`]; `explain` reports only which views were inferred.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrichmentExplain {
    /// Provenance bit mask of inferred views.
    pub inferred_mask: u8,
    /// Inferred views in fixed view order.
    pub inferred_views: Vec<View>,
}

/// Explain enrichment `inferred_mask` for one query and its fused kNN neighbours.
///
/// # Errors
/// Propagates [`enrich`] parameter errors.
pub fn explain_enrichment(
    query_index: Option<u32>,
    q: &ViewSet,
    fused_q: &[f32],
    neighbours: &[(u32, &ViewSet, u16)],
    p: &EnrichParams,
) -> Result<EnrichmentExplain, ContentError> {
    let result = enrich(query_index, q, fused_q, neighbours, p)?;
    let inferred_mask = result.inferred_mask();
    let inferred_views = View::ALL
        .iter()
        .copied()
        .filter(|view| inferred_mask & view.bit() != 0)
        .collect();
    Ok(EnrichmentExplain {
        inferred_mask,
        inferred_views,
    })
}

/// One rank list (name, per-mille weight, ordered node indices).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankListExplain {
    /// List name: `fused`, `text`, `struct`, `layout`, `code` or `graph`.
    pub name: &'static str,
    /// RRF weight in per-mille.
    pub weight_milli: u16,
    /// Ordered node indices in this list.
    pub indices: Vec<u32>,
}

impl From<RankListTrace> for RankListExplain {
    fn from(trace: RankListTrace) -> Self {
        Self {
            name: trace.name,
            weight_milli: trace.weight_milli,
            indices: trace.indices,
        }
    }
}

/// Full Related v2 ranking explanation: calibrated parameters, thresholds, top-k neighbours,
/// enrichment provenance and every rank list.
#[derive(Clone, Debug, PartialEq)]
pub struct RankingExplain {
    /// Final ranking result.
    pub ranking: RelatedRanking,
    /// Observed query view mask.
    pub query_mask: u8,
    /// Normalised query fusion weights, if valid.
    pub weights: Option<[f64; VIEW_COUNT]>,
    /// Calibrated Fusion parameters, or `None` when kNN/enrichment were disabled.
    pub calibrated: Option<SimilarityParams>,
    /// Effective thresholds per candidate mask (`None` when uncalibrated).
    pub thresholds: [Option<u16>; 32],
    /// Top-k fused neighbours from lazy kNN (empty when uncalibrated).
    pub neighbours: Vec<(u32, u16)>,
    /// Enrichment inferred-view provenance (`0` when none).
    pub inferred_mask: u8,
    /// Rank lists in fixed RRF order.
    pub lists: Vec<RankListExplain>,
}

fn trace_to_explain(
    ranking: RelatedRanking,
    trace: RankTrace,
    q: &RelatedQuery<'_>,
    table: &SimilarityTable,
    fuse: &FuseParams,
) -> RankingExplain {
    let calibrated = table.params(SpaceId::Fusion);
    let thresholds = calibrated
        .and_then(|params| explain_thresholds(q.query.mask(), params.tau_q16, fuse))
        .map_or([None; 32], |t| t.by_candidate_mask);
    let weights = weights(q.query, fuse);
    let lists = trace.lists.into_iter().map(RankListExplain::from).collect();
    RankingExplain {
        ranking,
        query_mask: trace.query_mask,
        weights,
        calibrated,
        thresholds,
        neighbours: trace.neighbours,
        inferred_mask: trace.inferred_mask,
        lists,
    }
}

/// Explain Related v2 with all intermediate lists, top-k neighbours, thresholds, weights and
/// calibrated parameters. Pure diagnostics; runtime uses [`crate::rank::rank_related_v2`].
///
/// # Errors
/// Same as [`crate::rank::rank_related_v2`].
pub fn explain_ranking(
    q: &RelatedQuery<'_>,
    table: &SimilarityTable,
    fuse: &FuseParams,
    enrich_params: &EnrichParams,
    params: &RelatedV2Params,
    cancel: &dyn Fn() -> bool,
) -> Result<RankingExplain, ContentError> {
    let (ranking, trace) = rank_related_v2_trace(q, table, fuse, enrich_params, params, cancel)?;
    Ok(trace_to_explain(ranking, trace, q, table, fuse))
}
