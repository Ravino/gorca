// SPDX-License-Identifier: GPL-3.0-or-later
//! Separately scored semantic alternative for `Uncovered` sources (`semantic_alt.v1`,
//! ADR-0037 §3.7).
//!
//! This module provides the pure parameters/result types and the direct one-content-hop
//! `ContentSimilar` scan. It never uses `psi`, a content graph or a fused index: eligible
//! candidates are scanned directly with the `similarity.v2` mask-ceiling-scaled fused
//! threshold, optionally enriched once with `enrich.v1`. Structural UI fallback is evaluated by
//! the caller from the presentation field's forward/reverse CSR.

use crate::enrich::{EnrichParams, enrich};
use crate::error::ContentError;
use crate::fusion::{
    FuseParams, PreparedFusedQuery, PreparedMaterializedQuery, Q16_STEP, effective_tau_q16,
    fast_dot_accelerated, fuse, materialized_fused_cos_q16, select_screened, threshold_min_cos,
};
use crate::similarity::{SimilarityTable, SpaceId};
use crate::views::ViewSet;

/// Version of the semantic-alternative parameters (frozen in 0.7c).
pub const SEMANTIC_ALT_VERSION: &str = "semantic_alt.v1";
/// Provisional base threshold equal to the frozen fused calibration (`similarity.v2`).
pub const SEMANTIC_ALT_TAU_Q16: u16 = 58_982;

/// Versioned semantic-alternative parameters.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SemanticAltParams {
    /// Table version (`semantic_alt.v1`).
    pub version: &'static str,
    /// Maximum content hops (only 1 in 0.7).
    pub max_content_hops: u8,
    /// Maximum UI-topology hops (<= 2).
    pub max_ui_hops: u8,
    /// Provisional fused base threshold (scaled per mask pair in `similarity.v2`).
    pub tau_q16: u16,
}

impl SemanticAltParams {
    /// `semantic_alt.v1`: one content hop, two UI hops, frozen base `58982`.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            version: SEMANTIC_ALT_VERSION,
            max_content_hops: 1,
            max_ui_hops: 2,
            tau_q16: SEMANTIC_ALT_TAU_Q16,
        }
    }
}

impl Default for SemanticAltParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// Candidate class of a semantic alternative. Separate from the Partial `psi` alternative.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SemanticAltKind {
    /// Direct fused content similarity (one content hop).
    ContentSimilar,
    /// UI topology proximity (<= 2 hops, ignoring `psi`).
    StructuralRelated,
}

impl SemanticAltKind {
    /// Stable protocol name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SemanticAltKind::ContentSimilar => "content_similar",
            SemanticAltKind::StructuralRelated => "structural_related",
        }
    }
}

/// One separately scored semantic alternative result.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SemanticAlt {
    /// Target node index in the same immutable field content view.
    pub target: u32,
    /// Candidate class.
    pub kind: SemanticAltKind,
    /// Content hops (1 for `ContentSimilar`) or UI hops (1..=2 for `StructuralRelated`).
    pub hops: u8,
    /// Fused Q16 cosine for `ContentSimilar`; `0` (ordinal ordering only) for structural.
    pub score_q16: u16,
    /// Provenance mask of views inferred by enrichment (0 when none).
    pub inferred_mask: u8,
}

/// Direct one-content-hop `ContentSimilar` semantic alternative scan.
///
/// Returns `Ok(None)` when the fused space is uncalibrated (fail closed: content similarity is
/// disabled and the caller may still use `StructuralRelated`), when the query has no views, or
/// when no eligible candidate passes the mask-ceiling-scaled threshold. `eligible` is evaluated
/// per candidate (Covered/policy/non-redacted/same-scope filter owned by the caller) and
/// excludes the query itself; `phi_q16` provides the target phi used only for ties.
///
/// # Errors
/// [`ContentError::InvalidParams`], [`ContentError::UnsupportedHops`],
/// [`ContentError::TooManyNodes`], [`ContentError::Cancelled`] or enrichment errors.
#[allow(clippy::too_many_arguments)]
pub fn semantic_alternative(
    query_index: u32,
    views: &[Option<ViewSet>],
    eligible: &dyn Fn(usize) -> bool,
    phi_q16: &dyn Fn(usize) -> u16,
    params: &SemanticAltParams,
    table: &SimilarityTable,
    fuse_params: &FuseParams,
    enrich_params: &EnrichParams,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<SemanticAlt>, ContentError> {
    if params.version.is_empty() || params.max_content_hops == 0 || params.max_ui_hops > 2 {
        return Err(ContentError::InvalidParams);
    }
    if params.max_content_hops > 1 {
        return Err(ContentError::UnsupportedHops);
    }
    if views.len() > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    // Uncalibrated fused space disables ContentSimilar without guessing a threshold.
    let Some(sim) = table.params(SpaceId::Fusion) else {
        return Ok(None);
    };
    let Some(q_view) = usize::try_from(query_index)
        .ok()
        .and_then(|i| views.get(i))
        .and_then(Option::as_ref)
    else {
        return Ok(None);
    };
    if cancel() {
        return Err(ContentError::Cancelled);
    }
    let mut scanned = 0usize;
    let check_cancel = |n: &mut usize| -> Result<(), ContentError> {
        *n += 1;
        if *n >= 128 {
            *n = 0;
            if cancel() {
                return Err(ContentError::Cancelled);
            }
        }
        Ok(())
    };

    // First pass: base fused scores against the mask-scaled threshold, also the neighbour list
    // for optional one-step enrichment. Query normalization/scales and per-mask thresholds are
    // computed once; scores are bit-identical to `fused_cos_q16`.
    let thresholds: [Option<u16>; 32] = std::array::from_fn(|m| {
        u8::try_from(m)
            .ok()
            .and_then(|mask| effective_tau_q16(params.tau_q16, q_view.mask(), mask, fuse_params))
    });
    let prepared = PreparedFusedQuery::new(q_view, fuse_params);
    let query_index_usize = query_index as usize;
    let mut admitted: Vec<(u32, u16, u16)> = Vec::new();
    if let Some(prepared) = &prepared {
        if fast_dot_accelerated() {
            // Exact-preserving screening (ADR-0038 NC-3): fast scores reject candidates below
            // the threshold and select the top `kmax` (or top 1 when `kmax == 0`) plus near-band
            // candidates; only those are rescored canonically and rechecked against the
            // threshold.
            let margin = prepared.screen_margin;
            let k_sel = usize::from(sim.kmax).max(1);
            let mut retained: Vec<(usize, f32)> = Vec::new();
            for (i, candidate) in views.iter().enumerate() {
                check_cancel(&mut scanned)?;
                if i == query_index_usize || !eligible(i) {
                    continue;
                }
                let Some(candidate) = candidate.as_ref() else {
                    continue;
                };
                let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                    continue;
                };
                let Some(fast) = prepared.score_fast_f64(candidate) else {
                    continue;
                };
                if fast + margin < threshold_min_cos(eff) {
                    continue;
                }
                #[allow(clippy::cast_possible_truncation)] // selection score is bounded by [-1, 1]
                retained.push((i, fast as f32));
            }
            let selected = select_screened(&retained, k_sel, 2.0 * margin + Q16_STEP);
            for i in selected {
                let Some(candidate) = views.get(i).and_then(Option::as_ref) else {
                    continue;
                };
                let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                    continue;
                };
                let Some(score) = prepared.score_q16(candidate) else {
                    continue;
                };
                if score < eff {
                    continue;
                }
                let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
                admitted.push((idx, score, phi_q16(i)));
            }
        } else {
            // Canonical scan on portable/non-SIMD hosts and `GORCA_CPU_DISABLE=all`.
            for (i, candidate) in views.iter().enumerate() {
                check_cancel(&mut scanned)?;
                if i == query_index_usize || !eligible(i) {
                    continue;
                }
                let Some(candidate) = candidate.as_ref() else {
                    continue;
                };
                let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                    continue;
                };
                let Some(score) = prepared.score_q16(candidate) else {
                    continue;
                };
                if score < eff {
                    continue;
                }
                let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
                admitted.push((idx, score, phi_q16(i)));
            }
        }
    } else {
        // Original canonical path when query-side preparation failed closed.
        for (i, candidate) in views.iter().enumerate() {
            check_cancel(&mut scanned)?;
            if i == query_index_usize || !eligible(i) {
                continue;
            }
            let Some(candidate) = candidate.as_ref() else {
                continue;
            };
            let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                continue;
            };
            let score = 0u16;
            if score < eff {
                continue;
            }
            let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
            admitted.push((idx, score, phi_q16(i)));
        }
    }
    if admitted.is_empty() {
        return Ok(None);
    }

    // Optional enrichment from the top-k admitted neighbours (same similarity.v2 predicate).
    let mut inferred_mask = 0u8;
    let mut q_aug: Option<std::sync::Arc<[f32]>> = None;
    admitted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let kmax = usize::from(sim.kmax);
    if let Some(fused_q) = fuse(q_view, fuse_params) {
        let mut refs: Vec<(u32, &ViewSet, u16)> = Vec::with_capacity(kmax.min(admitted.len()));
        for &(idx, score, _) in admitted.iter().take(kmax) {
            if let Some(Some(candidate)) = views.get(idx as usize) {
                refs.push((idx, candidate, score));
            }
        }
        if !refs.is_empty() {
            let enriched = enrich(Some(query_index), q_view, &fused_q, &refs, enrich_params)?;
            inferred_mask = enriched.inferred_mask();
            if inferred_mask != 0 {
                q_aug = Some(enriched.vector_arc());
            }
        }
    }

    let (target_index, best_score): (u32, u16) = if let Some(qa) = q_aug.as_deref() {
        // Enriched query: score every eligible candidate with the augmented fused vector and
        // the original query/candidate mask-scaled threshold. The normalized query and mask
        // scales are prepared once; screening selects the best fast candidate plus near-band
        // candidates and rescoring them canonically preserves the exact Q16/phi/index winner.
        let prepared_aug = PreparedMaterializedQuery::new(qa, fuse_params);
        let mut best: Option<(u32, u16, u16)> = None;
        if let Some(prepared_aug) = &prepared_aug {
            if fast_dot_accelerated() {
                let margin = prepared_aug.screen_margin;
                let mut retained: Vec<(usize, f32)> = Vec::new();
                for (i, candidate) in views.iter().enumerate() {
                    check_cancel(&mut scanned)?;
                    if i == query_index_usize || !eligible(i) {
                        continue;
                    }
                    let Some(candidate) = candidate.as_ref() else {
                        continue;
                    };
                    let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                        continue;
                    };
                    let Some(fast) = prepared_aug.score_fast_f64(candidate) else {
                        continue;
                    };
                    if fast + margin < threshold_min_cos(eff) {
                        continue;
                    }
                    #[allow(clippy::cast_possible_truncation)] // selection is bounded by [-1, 1]
                    retained.push((i, fast as f32));
                }
                let selected = select_screened(&retained, 1, 2.0 * margin + Q16_STEP);
                for i in selected {
                    let Some(candidate) = views.get(i).and_then(Option::as_ref) else {
                        continue;
                    };
                    let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                        continue;
                    };
                    let score = prepared_aug.score_q16(candidate).unwrap_or(0);
                    if score < eff {
                        continue;
                    }
                    let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
                    let candidate_best = (idx, score, phi_q16(i));
                    if best.is_none_or(|cur| better(candidate_best, cur)) {
                        best = Some(candidate_best);
                    }
                }
            } else {
                for (i, candidate) in views.iter().enumerate() {
                    check_cancel(&mut scanned)?;
                    if i == query_index_usize || !eligible(i) {
                        continue;
                    }
                    let Some(candidate) = candidate.as_ref() else {
                        continue;
                    };
                    let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                        continue;
                    };
                    let score = prepared_aug.score_q16(candidate).unwrap_or(0);
                    if score < eff {
                        continue;
                    }
                    let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
                    let candidate_best = (idx, score, phi_q16(i));
                    if best.is_none_or(|cur| better(candidate_best, cur)) {
                        best = Some(candidate_best);
                    }
                }
            }
        } else {
            for (i, candidate) in views.iter().enumerate() {
                check_cancel(&mut scanned)?;
                if i == query_index_usize || !eligible(i) {
                    continue;
                }
                let Some(candidate) = candidate.as_ref() else {
                    continue;
                };
                let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                    continue;
                };
                let score = materialized_fused_cos_q16(qa, candidate, fuse_params).unwrap_or(0);
                if score < eff {
                    continue;
                }
                let idx = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
                let candidate_best = (idx, score, phi_q16(i));
                if best.is_none_or(|cur| better(candidate_best, cur)) {
                    best = Some(candidate_best);
                }
            }
        }
        let Some(best) = best else {
            return Ok(None);
        };
        (best.0, best.1)
    } else {
        let mut best = admitted[0];
        for &candidate in &admitted[1..] {
            if better(candidate, best) {
                best = candidate;
            }
        }
        (best.0, best.1)
    };
    Ok(Some(SemanticAlt {
        target: target_index,
        kind: SemanticAltKind::ContentSimilar,
        hops: 1,
        score_q16: best_score,
        inferred_mask,
    }))
}

/// Whether `candidate` sorts before `current`: score desc, phi desc, index asc.
fn better(candidate: (u32, u16, u16), current: (u32, u16, u16)) -> bool {
    candidate.1 > current.1
        || (candidate.1 == current.1
            && (candidate.2 > current.2 || (candidate.2 == current.2 && candidate.0 < current.0)))
}

/// Offline-only two-content-hop semantic alternative evaluation (ADR-0039 §8 0.8.2/0.9c).
///
/// This entry point is intentionally not wired to the runtime: `SemanticAltParams::v1` and
/// [`semantic_alternative`] still reject `max_content_hops > 1` until an ADR amendment and the
/// gate decide otherwise. It evaluates one- and two-hop fused content paths over a calibrated
/// similarity graph, returning the best eligible target with its path score (`hops` 1 or 2,
/// `inferred_mask` always 0). One-hop edges are preferred on equal scores, then lower target
/// id; two-hop paths use the mean of the two edge cosines as the path score.
///
/// # Errors
/// [`ContentError::InvalidParams`], [`ContentError::Uncalibrated`],
/// [`ContentError::TooManyNodes`] or [`ContentError::Cancelled`].
#[allow(clippy::too_many_arguments)]
pub fn semantic_alternative_two_hop_offline(
    query_index: u32,
    views: &[Option<ViewSet>],
    eligible: &dyn Fn(usize) -> bool,
    phi_q16: &dyn Fn(usize) -> u16,
    params: &SemanticAltParams,
    table: &SimilarityTable,
    fuse_params: &FuseParams,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<SemanticAlt>, ContentError> {
    if params.version.is_empty()
        || params.max_content_hops == 0
        || params.max_content_hops > 2
        || params.max_ui_hops > 2
    {
        return Err(ContentError::InvalidParams);
    }
    if views.len() > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    let graph = crate::similarity::build_calibrated_graph(
        views,
        table,
        SpaceId::Fusion,
        fuse_params,
        &|_, _| false,
        cancel,
    )?;
    let Some(q_view) = usize::try_from(query_index)
        .ok()
        .and_then(|i| views.get(i))
        .and_then(Option::as_ref)
    else {
        return Ok(None);
    };
    let _ = q_view;
    if cancel() {
        return Err(ContentError::Cancelled);
    }
    let q_edges = graph.out_edges(query_index);
    let mut best: Option<(SemanticAlt, u16)> = None;
    let consider = |candidate: SemanticAlt, phi: u16, best: &mut Option<(SemanticAlt, u16)>| {
        let better = match best {
            None => true,
            Some((cur, cur_phi)) => {
                candidate.score_q16 > cur.score_q16
                    || (candidate.score_q16 == cur.score_q16
                        && (candidate.hops < cur.hops
                            || (candidate.hops == cur.hops
                                && (phi > *cur_phi
                                    || (phi == *cur_phi && candidate.target < cur.target)))))
            }
        };
        if better {
            *best = Some((candidate, phi));
        }
    };
    for edge in q_edges {
        if cancel() {
            return Err(ContentError::Cancelled);
        }
        let target = edge.to as usize;
        if edge.to != query_index {
            if eligible(target) {
                let alt = SemanticAlt {
                    target: edge.to,
                    kind: SemanticAltKind::ContentSimilar,
                    hops: 1,
                    score_q16: edge.cos_q16,
                    inferred_mask: 0,
                };
                consider(alt, phi_q16(target), &mut best);
            }
            if params.max_content_hops >= 2 {
                for second in graph.out_edges(edge.to) {
                    if cancel() {
                        return Err(ContentError::Cancelled);
                    }
                    if second.to == query_index || second.to == edge.to {
                        continue;
                    }
                    let t = second.to as usize;
                    if !eligible(t) {
                        continue;
                    }
                    let mean = u16::try_from(u32::midpoint(
                        u32::from(edge.cos_q16),
                        u32::from(second.cos_q16),
                    ))
                    .unwrap_or(u16::MAX);
                    let alt = SemanticAlt {
                        target: second.to,
                        kind: SemanticAltKind::ContentSimilar,
                        hops: 2,
                        score_q16: mean,
                        inferred_mask: 0,
                    };
                    consider(alt, phi_q16(t), &mut best);
                }
            }
        }
    }
    Ok(best.map(|(alt, _)| alt))
}
