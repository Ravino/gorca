// SPDX-License-Identifier: GPL-3.0-or-later
//! Separately scored semantic alternative for `Uncovered` sources (ADR-0037 §3.7, 0.7c).
//!
//! `ContentSimilar` is a direct one-content-hop scan over the prebuilt content views with the
//! `similarity.v2` mask-scaled threshold; `StructuralRelated` is a <=2-hop undirected UI BFS
//! that ignores `psi` and orders candidates by `(hops, tier, kind priority, phi, index)`. The
//! result never touches `psi`, `NodeField`, `gorca.field.v1` or the 0.6 `Partial` alternative.

use std::cmp::Reverse;
use std::sync::atomic::{AtomicBool, Ordering};

use gorca_content::{
    EnrichParams, FuseParams, SIMILARITY_V2, SemanticAlt, SemanticAltKind, SemanticAltParams,
    semantic_alternative,
};
use gorca_graph::types::EdgeKind;
use gorca_represent::CoverageStatus;
use gorca_represent::tables::WeightTable;

use super::related::RelatedIndex;
use super::{ReprError, ScopeField};

#[derive(Copy, Clone, Eq, PartialEq)]
struct StructuralCandidate {
    hops: u8,
    tier: u8,
    priority: [u8; 2],
    phi: u16,
    target: u32,
}

impl StructuralCandidate {
    fn key(self) -> (u8, u8, [u8; 2], Reverse<u16>, u32) {
        (
            self.hops,
            self.tier,
            self.priority,
            Reverse(self.phi),
            self.target,
        )
    }
}

fn status(field: &ScopeField, index: u32) -> Option<CoverageStatus> {
    field.snapshot.node(index)?.status_enum()
}

fn is_redacted(field: &ScopeField, index: u32) -> bool {
    field
        .identity(index)
        .is_some_and(|identity| identity.redacted)
        || status(field, index) == Some(CoverageStatus::Redacted)
}

fn is_covered_target(field: &ScopeField, index: u32) -> bool {
    status(field, index) == Some(CoverageStatus::Covered)
        && !is_redacted(field, index)
        && field.target(index).is_some()
}

fn neighbors(field: &ScopeField, index: u32) -> Vec<(u32, EdgeKind)> {
    let snapshot = &field.snapshot;
    let mut out = Vec::new();
    for (to, kind, _weight, _psi) in snapshot.outgoing(index) {
        if to != index {
            out.push((to, kind));
        }
    }
    for (source, edge) in snapshot.incoming(index) {
        if source != index
            && let Some(&kind) = snapshot
                .edge_kinds
                .get(usize::try_from(edge).unwrap_or(usize::MAX))
        {
            out.push((source, kind));
        }
    }
    out
}

/// `StructuralRelated` fallback: BFS up to `params.max_ui_hops` over the undirected UI topology
/// (forward + reverse CSR), ignoring `psi`, skipping redacted nodes and requiring Covered
/// non-redacted targets. Ordering: `(hops asc, tier asc, kind priority asc, target phi desc,
/// target index asc)`; `score_q16 = 0` (ordinal only).
///
/// # Errors
/// [`ReprError::Canceled`] when cancellation is observed.
pub(crate) fn structural_alternative(
    field: &ScopeField,
    query: u32,
    params: &SemanticAltParams,
    table: &WeightTable,
    cancel: &AtomicBool,
) -> Result<Option<SemanticAlt>, ReprError> {
    if params.version.is_empty() || params.max_ui_hops == 0 || params.max_ui_hops > 2 {
        return Ok(None);
    }
    if status(field, query) != Some(CoverageStatus::Uncovered)
        || field.snapshot.node(query).is_none()
        || field.snapshot.node_count() > u32::MAX as usize
    {
        return Ok(None);
    }
    let mut best: Option<StructuralCandidate> = None;
    let mut checks = 0usize;
    let mut tick = || -> Result<(), ReprError> {
        checks = checks.saturating_add(1);
        if checks >= 128 {
            checks = 0;
            if cancel.load(Ordering::Relaxed) {
                return Err(ReprError::Canceled);
            }
        }
        Ok(())
    };
    let consider = |best: &mut Option<StructuralCandidate>, candidate: StructuralCandidate| {
        if best.is_none_or(|cur| candidate.key() < cur.key()) {
            *best = Some(candidate);
        }
    };
    let direct = neighbors(field, query);
    for &(mid, kind1) in &direct {
        tick()?;
        if mid == query || is_redacted(field, mid) {
            continue;
        }
        let tier1 = table.tier(kind1);
        let prio1 = table.priority(kind1);
        if is_covered_target(field, mid) {
            let phi = field.snapshot.node(mid).map_or(0, |node| node.phi);
            consider(
                &mut best,
                StructuralCandidate {
                    hops: 1,
                    tier: tier1,
                    priority: [prio1, 0],
                    phi,
                    target: mid,
                },
            );
        }
        if params.max_ui_hops < 2 {
            continue;
        }
        let second = neighbors(field, mid);
        for (target, kind2) in second {
            tick()?;
            if target == query || target == mid || is_redacted(field, target) {
                continue;
            }
            if !is_covered_target(field, target) {
                continue;
            }
            let tier2 = table.tier(kind2);
            let prio2 = table.priority(kind2);
            let phi = field.snapshot.node(target).map_or(0, |node| node.phi);
            consider(
                &mut best,
                StructuralCandidate {
                    hops: 2,
                    tier: tier1.max(tier2),
                    priority: [prio1, prio2],
                    phi,
                    target,
                },
            );
        }
    }
    Ok(best.map(|candidate| SemanticAlt {
        target: candidate.target,
        kind: SemanticAltKind::StructuralRelated,
        hops: candidate.hops,
        score_q16: 0,
        inferred_mask: 0,
    }))
}

/// Compute the lazy semantic alternative for one `Uncovered` node: `ContentSimilar` first
/// (one content hop, mask-scaled `similarity.v2` threshold, optional enrichment), then
/// `StructuralRelated` (<= 2 UI hops, ignoring `psi`) when no content candidate exists.
///
/// # Errors
/// [`ReprError::Canceled`] when cancellation is observed, or [`ReprError::Internal`] for an
/// invalid content computation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_semantic_alt(
    field: &ScopeField,
    index: Option<&RelatedIndex>,
    field_node: u32,
    related_node: Option<u32>,
    cancel: &AtomicBool,
) -> Result<Option<SemanticAlt>, ReprError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ReprError::Canceled);
    }
    if status(field, field_node) != Some(CoverageStatus::Uncovered) {
        return Ok(None);
    }
    let params = SemanticAltParams::v1();
    let aligned = index.and_then(|index| {
        let related_node = related_node?;
        (field.snapshot.node_count() == index.nodes.len()
            && field.target(field_node).map(|t| t.node)
                == index.target(related_node).map(|t| t.node))
        .then_some((index, related_node))
    });
    if let Some((index, related_node)) = aligned {
        let views = index.content_views();
        let eligible = |i: usize| -> bool {
            u32::try_from(i).is_ok_and(|idx| idx != related_node && is_covered_target(field, idx))
        };
        let phi_q16 = |i: usize| -> u16 {
            u32::try_from(i)
                .ok()
                .and_then(|idx| field.snapshot.node(idx))
                .map_or(0, |node| node.phi)
        };
        let cancelled = || cancel.load(Ordering::Relaxed);
        let content = semantic_alternative(
            related_node,
            views,
            &eligible,
            &phi_q16,
            &params,
            &SIMILARITY_V2,
            &FuseParams::v1(),
            &EnrichParams::v1(),
            &cancelled,
        )
        .map_err(|err| match err {
            gorca_content::ContentError::Cancelled => ReprError::Canceled,
            gorca_content::ContentError::InvalidMask
            | gorca_content::ContentError::InvalidVector(_)
            | gorca_content::ContentError::NonFiniteVector
            | gorca_content::ContentError::InvalidPriors
            | gorca_content::ContentError::InvalidParams
            | gorca_content::ContentError::Uncalibrated(_)
            | gorca_content::ContentError::TooManyNodes
            | gorca_content::ContentError::InvalidEnrich
            | gorca_content::ContentError::UnsupportedHops
            | gorca_content::ContentError::InvalidRanking
            | gorca_content::ContentError::Export => ReprError::Internal,
        })?;
        if let Some(alt) = content {
            // Content candidates always win over structural candidates.
            return Ok(Some(alt));
        }
    }
    structural_alternative(field, field_node, &params, &WeightTable::v1(), cancel)
}

/// Test helper: absolute path for semantic alternative computation with optional content index.
#[cfg(test)]
pub(crate) fn test_compute_semantic_alt(
    field: &ScopeField,
    index: Option<&RelatedIndex>,
    field_node: u32,
    related_node: Option<u32>,
) -> Result<Option<SemanticAlt>, ReprError> {
    compute_semantic_alt(
        field,
        index,
        field_node,
        related_node,
        &AtomicBool::new(false),
    )
}

/// Unit-mask helper used by tests to construct a deterministic view set.
#[cfg(test)]
pub(crate) fn test_unit_mask_viewset(mask: u8) -> gorca_content::ViewSet {
    let mut vectors: [Option<std::sync::Arc<[f32]>>; gorca_content::VIEW_COUNT] =
        Default::default();
    for view in gorca_content::View::ALL {
        if mask & view.bit() != 0 {
            let mut v = vec![0.0f32; view.dim()];
            v[0] = 1.0;
            vectors[view.index()] = Some(v.into());
        }
    }
    gorca_content::ViewSet::new(mask, vectors).expect("unit viewset")
}
