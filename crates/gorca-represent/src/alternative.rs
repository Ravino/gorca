// SPDX-License-Identifier: GPL-3.0-or-later
//! Nearest covered alternative precompute (ADR-0036 §3.6).
//!
//! For every `Partial` node the field build precomputes at most one best path of at most
//! [`MAX_ALT_HOPS`](crate::units::MAX_ALT_HOPS) hops along the undirected overlay (forward +
//! reverse CSR; edges with `psi > 0` only; intermediates may be any non-redacted node,
//! including transparent structural containers; targets must be `Covered`). Two deterministic
//! relaxation passes over the edge list take `O(n + e)`. Every other status stores
//! [`NO_ALTERNATIVE`] (ADR-0036 r1.1 MF-3 resolution).

use std::cmp::Reverse;

use gorca_graph::types::EdgeKind;

use crate::field::NodeField;
use crate::math::{CoverageStatus, endpoint_coverage};
use crate::tables::WeightTable;
use crate::units::{Frac16, MAX_ALT_HOPS, ONE16};

/// Sentinel stored in `NodeField::alt_target` when there is no covered alternative.
pub const NO_ALTERNATIVE: u32 = u32::MAX;

/// Public query view of a node's precomputed covered alternative.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Alternative {
    /// Target node index in the same immutable field snapshot.
    pub target: u32,
    /// Number of hops (`1` or `2`).
    pub hops: u8,
    /// First edge kind on the path (used for the spoken relation word).
    pub kind: EdgeKind,
}

/// Decode an [`EdgeKind`] from its stable ordinal.
#[must_use]
pub fn edge_kind_from_ordinal(ordinal: u8) -> Option<EdgeKind> {
    match ordinal {
        0 => Some(EdgeKind::Child),
        1 => Some(EdgeKind::FlowNext),
        2 => Some(EdgeKind::LabelledBy),
        3 => Some(EdgeKind::DescribedBy),
        4 => Some(EdgeKind::Controls),
        5 => Some(EdgeKind::FlowsTo),
        6 => Some(EdgeKind::GeomBelow),
        7 => Some(EdgeKind::GeomRightOf),
        _ => None,
    }
}

/// One candidate path held during precompute.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct AltBest {
    pub tier: u8,
    pub min_phi: u16,
    pub min_psi: u16,
    pub hops: u8,
    pub target: u32,
    /// Deterministic kind-priority sequence along the path (first hop first).
    pub kind_seq: [u8; MAX_ALT_HOPS as usize],
    pub first_kind: u8,
}

impl AltBest {
    fn key(&self) -> (u8, Reverse<u16>, Reverse<u16>, u8, u32, [u8; 2]) {
        (
            self.tier,
            Reverse(self.min_phi),
            Reverse(self.min_psi),
            self.hops,
            self.target,
            self.kind_seq,
        )
    }

    pub(crate) fn is_better_than(&self, other: &AltBest) -> bool {
        self.key() < other.key()
    }
}

fn idx_of(node: u32) -> usize {
    usize::try_from(node).unwrap_or(usize::MAX)
}

/// Two-pass relaxation over the forward edge list (each directed edge is traversable in both
/// directions, which is the undirected overlay). Returns the best candidate per node.
#[allow(clippy::too_many_arguments)]
pub(crate) fn precompute(
    nodes: &[NodeField],
    edge_offsets: &[u32],
    edge_targets: &[u32],
    edge_kinds: &[EdgeKind],
    edge_psi: &[u16],
    table: &WeightTable,
    max_hops: u8,
    cancel: &dyn Fn() -> bool,
) -> Option<Vec<Option<AltBest>>> {
    if cancel() {
        return None;
    }
    let n = nodes.len();
    let mut best: Vec<Option<AltBest>> = vec![None; n];
    let hops_limit = max_hops.min(MAX_ALT_HOPS);
    if hops_limit == 0 || n == 0 {
        return Some(best);
    }
    // Pass 0: each Covered node is a candidate for itself (hop 0).
    for (i, node) in nodes.iter().enumerate() {
        if i % 256 == 0 && cancel() {
            return None;
        }
        if CoverageStatus::from_code(node.status) == Some(CoverageStatus::Covered) {
            best[i] = Some(AltBest {
                tier: 0,
                min_phi: node.phi,
                min_psi: ONE16,
                hops: 0,
                target: u32::try_from(i).unwrap_or(u32::MAX),
                kind_seq: [0; MAX_ALT_HOPS as usize],
                first_kind: 0,
            });
        }
    }
    // Endpoint coverage c(v) used in the path score.
    let cov: Vec<u16> = nodes
        .iter()
        .map(|node| {
            let status = CoverageStatus::from_code(node.status).unwrap_or(CoverageStatus::Unknown);
            endpoint_coverage(status, Frac16(node.phi)).0
        })
        .collect();

    // Pass 1: relax every undirected edge from a hop-0/covered neighbour.
    let m = edge_targets.len().min(edge_kinds.len()).min(edge_psi.len());
    let edge_iter = |u: usize, f: &mut dyn FnMut(usize, usize)| {
        let (lo, hi) = if u + 1 < edge_offsets.len() {
            let lo = idx_of(edge_offsets[u]).min(m);
            let hi = idx_of(edge_offsets[u + 1]).min(m).max(lo);
            (lo, hi)
        } else {
            (0, 0)
        };
        for (offset, &raw_target) in edge_targets[lo..hi].iter().enumerate() {
            if cancel() {
                return;
            }
            let t = idx_of(raw_target);
            if t < n {
                f(lo + offset, t);
            }
        }
    };
    for u in 0..n {
        if u % 256 == 0 && cancel() {
            return None;
        }
        edge_iter(u, &mut |e, v| {
            let psi_val = edge_psi[e];
            if psi_val == 0 {
                return;
            }
            let kind = edge_kinds[e];
            let tier = table.tier(kind);
            let prio = table.priority(kind);
            let ordinal = kind.ordinal();
            if CoverageStatus::from_code(nodes[v].status) == Some(CoverageStatus::Covered) {
                let cand = AltBest {
                    tier,
                    min_phi: cov[u].min(nodes[v].phi),
                    min_psi: psi_val,
                    hops: 1,
                    target: u32::try_from(v).unwrap_or(u32::MAX),
                    kind_seq: [prio, 0],
                    first_kind: ordinal,
                };
                if best[u].is_none_or(|cur| cand.is_better_than(&cur)) {
                    best[u] = Some(cand);
                }
            }
            if CoverageStatus::from_code(nodes[u].status) == Some(CoverageStatus::Covered) {
                let cand = AltBest {
                    tier,
                    min_phi: cov[v].min(nodes[u].phi),
                    min_psi: psi_val,
                    hops: 1,
                    target: u32::try_from(u).unwrap_or(u32::MAX),
                    kind_seq: [prio, 0],
                    first_kind: ordinal,
                };
                if best[v].is_none_or(|cur| cand.is_better_than(&cur)) {
                    best[v] = Some(cand);
                }
            }
        });
    }
    if cancel() {
        return None;
    }
    if hops_limit < 2 {
        return Some(best);
    }
    // Pass 2: relax from each node's best hop-1 candidate (snapshot before mutating).
    let prev = best.clone();
    for u in 0..n {
        if u % 256 == 0 && cancel() {
            return None;
        }
        edge_iter(u, &mut |e, v| {
            let psi_val = edge_psi[e];
            if psi_val == 0 {
                return;
            }
            let kind = edge_kinds[e];
            let tier = table.tier(kind);
            let prio = table.priority(kind);
            let ordinal = kind.ordinal();
            if let Some(other) = prev[v]
                && other.hops == 1
            {
                let cand = AltBest {
                    tier: tier.max(other.tier),
                    min_phi: cov[u].min(other.min_phi),
                    min_psi: psi_val.min(other.min_psi),
                    hops: 2,
                    target: other.target,
                    kind_seq: [prio, other.kind_seq[0]],
                    first_kind: ordinal,
                };
                if best[u].is_none_or(|cur| cand.is_better_than(&cur)) {
                    best[u] = Some(cand);
                }
            }
            if let Some(other) = prev[u]
                && other.hops == 1
            {
                let cand = AltBest {
                    tier: tier.max(other.tier),
                    min_phi: cov[v].min(other.min_phi),
                    min_psi: psi_val.min(other.min_psi),
                    hops: 2,
                    target: other.target,
                    kind_seq: [prio, other.kind_seq[0]],
                    first_kind: ordinal,
                };
                if best[v].is_none_or(|cur| cand.is_better_than(&cur)) {
                    best[v] = Some(cand);
                }
            }
        });
    }
    if cancel() {
        return None;
    }
    Some(best)
}
