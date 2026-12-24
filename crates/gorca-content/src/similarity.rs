// SPDX-License-Identifier: GPL-3.0-or-later
//! Content similarity graph (`similarity.v2`), per-space calibration and lazy fused kNN
//! (ADR-0037 §3.4).
//!
//! Edges are self-excluded, directed top-`kmax` (or an explicit symmetric mode), thresholded by
//! a per-space calibrated `tau_q16` (mask-ceiling scaled in the fused space, §3.4.1), with
//! deterministic tie-break `(cos_q16 desc, index asc)`.
//! An uncalibrated space fails closed with [`ContentError::Uncalibrated`]; no default threshold
//! is guessed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use smallvec::SmallVec;

use crate::error::ContentError;
use crate::fusion::{
    FuseParams, PreparedFusedQuery, Q16_STEP, cos_q16 as noalloc_cos_q16, effective_tau_q16,
    fast_dot_accelerated, fused_cos_q16, q16_from_cosine, select_screened, threshold_min_cos,
    weights,
};
use crate::views::{View, ViewSet};

/// Version of the calibrated similarity table and graph rules.
pub const SIMILARITY_VERSION: &str = "similarity.v2";
/// Version of the learned-weight calibrated similarity table (ADR-0039 §6.1).
pub const SIMILARITY_V3_VERSION: &str = "similarity.v3";
/// Version of the learned v2 (attention/enrichment) calibrated similarity table.
pub const SIMILARITY_V4_VERSION: &str = "similarity.v4";
/// Bounded degree cap accepted by the graph builder and kNN.
pub const MAX_KMAX: u16 = 1024;
/// Bounded node cap for the offline/fixture full all-pairs graph (the snapshot limit).
pub const MAX_GRAPH_NODES: usize = 50_000;
/// ADR-0037 §3.4 base calibration grid (cosine values).
pub const BASE_TAU_GRID_COS: [f64; 10] =
    [0.15, 0.20, 0.25, 0.30, 0.35, 0.40, 0.45, 0.50, 0.55, 0.60];
/// Extended calibration tail: short structural/layout/code token strings have a high
/// cross-cluster cosine baseline, so the base grid can hit its upper boundary.
pub const EXTENDED_TAU_GRID_COS: [f64; 17] = [
    0.15, 0.20, 0.25, 0.30, 0.35, 0.40, 0.45, 0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80, 0.85, 0.90,
    0.95,
];
/// Provisional degree cap grid.
pub const KMAX_GRID: [u16; 4] = [8, 16, 32, 50];

/// A similarity space: one single-view encoder space or the fused `fusion.v1` space.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum SpaceId {
    /// A single content view's encoder space.
    View(View),
    /// The fused D=512 block space (`fusion.v1`).
    Fusion,
}

impl SpaceId {
    /// Stable internal name for diagnostics/goldens.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SpaceId::View(view) => view.name(),
            SpaceId::Fusion => "fusion",
        }
    }
}

/// Symmetric edge mode (D-4): directed is the default for message passing/enrichment.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SymMode {
    /// Out-edges only.
    Directed,
    /// Union of directed top-k edges, emitted in both directions.
    SymUnion,
    /// Edge retained only when both endpoints select each other, emitted in both directions.
    MutualTopK,
}

impl SymMode {
    /// Stable internal name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SymMode::Directed => "directed",
            SymMode::SymUnion => "sym_union",
            SymMode::MutualTopK => "mutual_topk",
        }
    }
}

/// Concrete similarity parameters for one space.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SimilarityParams {
    /// Table version.
    pub version: &'static str,
    /// Space this parameter set belongs to.
    pub space: SpaceId,
    /// Calibrated Q16 edge threshold (`cos_q16 >= tau_q16`).
    pub tau_q16: u16,
    /// Calibrated maximum out-degree (`1..=MAX_KMAX`).
    pub kmax: u16,
    /// Edge symmetrisation mode.
    pub mode: SymMode,
}

/// One calibrated similarity-space row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CalibratedSpace {
    /// Space.
    pub space: SpaceId,
    /// Calibrated threshold.
    pub tau_q16: u16,
    /// Calibrated degree cap.
    pub kmax: u16,
    /// Edge mode.
    pub mode: SymMode,
}

/// Versioned calibrated table. Missing entries fail closed.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SimilarityTable {
    /// Table version.
    pub version: &'static str,
    /// Calibrated rows.
    pub entries: &'static [CalibratedSpace],
}

/// Frozen `similarity.v2` calibration values measured by
/// `tools/research/representation/backend_reference.py` (see `content_vectors.json`).
/// Numeric rows are unchanged from `similarity.v1`; the fused-space predicate scales the base
/// threshold by the mask ceiling (§3.4.1).
pub const SIMILARITY_V2_ENTRIES: [CalibratedSpace; 5] = [
    CalibratedSpace {
        space: SpaceId::View(View::Text),
        tau_q16: 19_661,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Struct),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Layout),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Code),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::Fusion,
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
];

/// The frozen `similarity.v2` table.
pub const SIMILARITY_V2: SimilarityTable = SimilarityTable {
    version: SIMILARITY_VERSION,
    entries: &SIMILARITY_V2_ENTRIES,
};

/// Frozen `similarity.v3` calibration values measured by `tools/research/weights/train_weights.py`
/// for the shipped own pack (`crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt`). Learned
/// operators use the rows carried in the verified pack; this table mirrors them for callers that
/// need the calibrated constants without opening a pack.
pub const SIMILARITY_V3_ENTRIES: [CalibratedSpace; 5] = [
    CalibratedSpace {
        space: SpaceId::View(View::Text),
        tau_q16: 42_598,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Struct),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Layout),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Code),
        tau_q16: 62_258,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::Fusion,
        tau_q16: 45_875,
        kmax: 16,
        mode: SymMode::Directed,
    },
];

/// The frozen `similarity.v3` table mirroring the shipped own pack's calibration.
pub const SIMILARITY_V3: SimilarityTable = SimilarityTable {
    version: SIMILARITY_V3_VERSION,
    entries: &SIMILARITY_V3_ENTRIES,
};

/// Frozen `similarity.v4` calibration for the learned v2 attention/enrichment pack. v4 keeps
/// the mask-ceiling fused predicate and adds the learned v2 calibration rows; entries are
/// calibrated on the fit+val corpus pool and never on held-out topics.
pub const SIMILARITY_V4_ENTRIES: [CalibratedSpace; 5] = [
    CalibratedSpace {
        space: SpaceId::View(View::Text),
        tau_q16: 42_598,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Struct),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Layout),
        tau_q16: 58_982,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::View(View::Code),
        tau_q16: 62_258,
        kmax: 16,
        mode: SymMode::Directed,
    },
    CalibratedSpace {
        space: SpaceId::Fusion,
        tau_q16: 45_875,
        kmax: 16,
        mode: SymMode::Directed,
    },
];

/// The frozen `similarity.v4` table for learned v2 packs.
pub const SIMILARITY_V4: SimilarityTable = SimilarityTable {
    version: SIMILARITY_V4_VERSION,
    entries: &SIMILARITY_V4_ENTRIES,
};

const fn str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut i = 0;
    while i < ab.len() {
        if ab[i] != bb[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl SimilarityTable {
    /// Look up calibrated parameters for `space`. Returns `None` for an uncalibrated space or a
    /// table with an empty/non-`similarity.v2` version.
    #[must_use]
    pub const fn params(&self, space: SpaceId) -> Option<SimilarityParams> {
        if self.version.is_empty()
            || (!str_eq(self.version, SIMILARITY_VERSION)
                && !str_eq(self.version, SIMILARITY_V3_VERSION)
                && !str_eq(self.version, SIMILARITY_V4_VERSION))
        {
            return None;
        }
        let mut i = 0;
        while i < self.entries.len() {
            let row = self.entries[i];
            if matches!(
                (row.space, space),
                (SpaceId::View(a), SpaceId::View(b)) if a as u8 == b as u8
            ) || matches!((row.space, space), (SpaceId::Fusion, SpaceId::Fusion))
            {
                return Some(SimilarityParams {
                    version: self.version,
                    space: row.space,
                    tau_q16: row.tau_q16,
                    kmax: row.kmax,
                    mode: row.mode,
                });
            }
            i += 1;
        }
        None
    }

    /// Whether `space` has a calibrated entry.
    #[must_use]
    pub fn is_calibrated(&self, space: SpaceId) -> bool {
        self.params(space).is_some()
    }
}

/// One content similarity edge (separate from `gorca-graph::EdgeKind`; no `psi`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct ContentEdge {
    /// Source node index.
    pub from: u32,
    /// Target node index.
    pub to: u32,
    /// Quantised cosine.
    pub cos_q16: u16,
    /// Edge weight in per-mille (`round_half_up(cos_q16 * 1000 / 65535)`, clamped 1..=1000).
    pub weight_milli: u16,
    /// Intersection of the contributing view masks.
    pub views_mask: u8,
}

/// Deterministic sorted edge list of a content similarity graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentGraph {
    edges: Arc<[ContentEdge]>,
    node_count: u32,
}

impl ContentGraph {
    /// Sorted edges `(from asc, to asc, views_mask asc)`.
    #[must_use]
    pub fn edges(&self) -> &[ContentEdge] {
        &self.edges
    }

    /// Node count of the input slice.
    #[must_use]
    pub const fn node_count(&self) -> u32 {
        self.node_count
    }

    /// Whether there are no edges.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    /// Out-edges of `from` in sorted order (binary search range).
    #[must_use]
    pub fn out_edges(&self, from: u32) -> &[ContentEdge] {
        let start = self.edges.partition_point(|e| e.from < from);
        let end = self.edges.partition_point(|e| e.from <= from);
        &self.edges[start..end]
    }
}

/// Edge weight per-mille from `cos_q16`.
#[must_use]
pub fn edge_weight_milli(cos_q16: u16) -> u16 {
    let num = u64::from(cos_q16) * 1000;
    let den = 65_535u64;
    let rounded = (2 * num + den) / (2 * den);
    let clamped = rounded.clamp(1, 1000);
    #[allow(clippy::cast_possible_truncation)]
    {
        clamped as u16
    }
}

/// Similarity and contributing-view mask for one ordered pair in `space`.
fn space_similarity(
    space: SpaceId,
    a: &ViewSet,
    b: &ViewSet,
    fuse: &FuseParams,
) -> Option<(u16, u8)> {
    match space {
        SpaceId::View(view) => {
            let va = a.get(view)?;
            let vb = b.get(view)?;
            let c = noalloc_cos_q16(va, vb);
            Some((c, view.bit()))
        }
        SpaceId::Fusion => {
            let inter = a.mask() & b.mask();
            if inter == 0 {
                return None;
            }
            if weights(a, fuse).is_none() || weights(b, fuse).is_none() {
                return None;
            }
            Some((fused_cos_q16(a, b, fuse), inter))
        }
    }
}

/// Whether a scored pair is admitted under the space's threshold rule. Single-view spaces use
/// the raw calibrated threshold; the fused space scales it by the mask ceiling (§3.4.1).
fn pair_admitted(
    space: SpaceId,
    tau_q16: u16,
    a: &ViewSet,
    b: &ViewSet,
    cos_q16: u16,
    fuse: &FuseParams,
) -> bool {
    match space {
        SpaceId::View(_) => cos_q16 >= tau_q16,
        SpaceId::Fusion => {
            effective_tau_q16(tau_q16, a.mask(), b.mask(), fuse).is_some_and(|eff| cos_q16 >= eff)
        }
    }
}

fn validate_params(p: &SimilarityParams) -> Result<(), ContentError> {
    if p.version.is_empty() || p.kmax == 0 || p.kmax > MAX_KMAX {
        return Err(ContentError::InvalidParams);
    }
    Ok(())
}

/// Build a content graph with explicit parameters. `space: SpaceId::Fusion` uses `fuse`;
/// `View(_)` parameters ignore `fuse`. `dup_keys(i, j)` must be symmetric and returns true when
/// two nodes share a present Text or Code content key (duplicates are excluded from edges).
/// Cancellation is checked at least every 128 candidate pairs.
///
/// # Errors
/// [`ContentError::InvalidParams`], [`ContentError::TooManyNodes`] or [`ContentError::Cancelled`].
#[allow(clippy::needless_range_loop)]
pub fn build_content_graph(
    views: &[Option<ViewSet>],
    p: &SimilarityParams,
    fuse: &FuseParams,
    dup_keys: &dyn Fn(usize, usize) -> bool,
    cancel: &dyn Fn() -> bool,
) -> Result<ContentGraph, ContentError> {
    validate_params(p)?;
    let n = views.len();
    if n > MAX_GRAPH_NODES || n > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    let mut directed: BTreeMap<(u32, u32), (u16, u8)> = BTreeMap::new();
    let mut pairs_since_cancel = 0usize;
    for i in 0..n {
        let Some(vi) = views[i].as_ref() else {
            continue;
        };
        if cancel() {
            return Err(ContentError::Cancelled);
        }
        let mut scored: Vec<(u16, u32, u8)> = Vec::new();
        for j in 0..n {
            pairs_since_cancel += 1;
            if pairs_since_cancel >= 128 {
                pairs_since_cancel = 0;
                if cancel() {
                    return Err(ContentError::Cancelled);
                }
            }
            if i == j {
                continue;
            }
            let Some(vj) = views[j].as_ref() else {
                continue;
            };
            if dup_keys(i, j) {
                continue;
            }
            let Some((c, mask)) = space_similarity(p.space, vi, vj, fuse) else {
                continue;
            };
            if !pair_admitted(p.space, p.tau_q16, vi, vj, c, fuse) {
                continue;
            }
            let j32 = u32::try_from(j).map_err(|_| ContentError::TooManyNodes)?;
            scored.push((c, j32, mask));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let i32 = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
        for (c, j32, mask) in scored.into_iter().take(usize::from(p.kmax)) {
            directed.insert((i32, j32), (c, mask));
        }
    }
    let mut selected: BTreeMap<(u32, u32), (u16, u8)> = BTreeMap::new();
    match p.mode {
        SymMode::Directed => selected = directed,
        SymMode::SymUnion => {
            for (&(i, j), &payload) in &directed {
                selected.insert((i, j), payload);
                selected.insert((j, i), payload);
            }
        }
        SymMode::MutualTopK => {
            for (&(i, j), &payload) in &directed {
                if directed.contains_key(&(j, i)) {
                    selected.insert((i, j), payload);
                }
            }
        }
    }
    let mut edges = Vec::with_capacity(selected.len());
    for ((from, to), (cos_q16, views_mask)) in selected {
        edges.push(ContentEdge {
            from,
            to,
            cos_q16,
            weight_milli: edge_weight_milli(cos_q16),
            views_mask,
        });
    }
    edges.sort_by_key(|e| (e.from, e.to, e.views_mask));
    #[allow(clippy::cast_possible_truncation)]
    let node_count = n as u32;
    Ok(ContentGraph {
        edges: edges.into(),
        node_count,
    })
}

/// Build a graph only when `space` has a calibrated `(tau_q16, kmax)` row in `table`; an
/// uncalibrated space fails closed with [`ContentError::Uncalibrated`].
///
/// # Errors
/// [`ContentError::Uncalibrated`], plus [`build_content_graph`] failures.
pub fn build_calibrated_graph(
    views: &[Option<ViewSet>],
    table: &SimilarityTable,
    space: SpaceId,
    fuse: &FuseParams,
    dup_keys: &dyn Fn(usize, usize) -> bool,
    cancel: &dyn Fn() -> bool,
) -> Result<ContentGraph, ContentError> {
    let params = table
        .params(space)
        .ok_or(ContentError::Uncalibrated(space))?;
    build_content_graph(views, &params, fuse, dup_keys, cancel)
}

/// Lazy fused kNN over candidates: computes `fused_cos_q16(q, c)` for candidates passing
/// `filter`, keeps those whose cosine is at least the mask-ceiling-scaled effective threshold
/// `effective_tau_q16(tau_base, q.mask, c.mask)` (§3.4.1), orders `(cos_q16 desc, node index
/// asc)` and truncates to `k`. Disjoint masks or invalid priors admit no candidate. `k` is
/// bounded by [`MAX_KMAX`]; cancellation is checked every 128 candidates.
///
/// # Errors
/// [`ContentError::InvalidParams`], [`ContentError::TooManyNodes`] or [`ContentError::Cancelled`].
pub fn knn_fused(
    q: &ViewSet,
    candidates: &[Option<ViewSet>],
    k: usize,
    tau_q16: u16,
    fuse: &FuseParams,
    filter: &dyn Fn(usize) -> bool,
    cancel: &dyn Fn() -> bool,
) -> Result<SmallVec<[(u32, u16); 16]>, ContentError> {
    if k > usize::from(MAX_KMAX) {
        return Err(ContentError::InvalidParams);
    }
    if k == 0 {
        return Ok(SmallVec::new());
    }
    if candidates.len() > u32::MAX as usize {
        return Err(ContentError::TooManyNodes);
    }
    let thresholds: [Option<u16>; 32] = std::array::from_fn(|m| {
        u8::try_from(m)
            .ok()
            .and_then(|mask| effective_tau_q16(tau_q16, q.mask(), mask, fuse))
    });
    // Query-side normalization, weights and per-mask scales are computed once; candidates use
    // their precomputed stored norms. Exact-preserving screening (ADR-0038 NC-3): a bounded
    // per-view fast score rejects candidates below the mask threshold and selects the top-m
    // plus near-band candidates; only those are rescored canonically, so output Q16 scores and
    // order are bit-identical to a full canonical scan.
    let Some(prepared) = PreparedFusedQuery::new(q, fuse) else {
        return Ok(SmallVec::new());
    };
    let mut scored: Vec<(u32, u16)> = Vec::new();
    if fast_dot_accelerated() {
        let margin = prepared.screen_margin;
        let mut retained: Vec<(usize, f32)> = Vec::new();
        for (i, candidate) in candidates.iter().enumerate() {
            if i % 128 == 0 && cancel() {
                return Err(ContentError::Cancelled);
            }
            let Some(c) = candidate.as_ref() else {
                continue;
            };
            if !filter(i) {
                continue;
            }
            let Some(eff) = thresholds[usize::from(c.mask())] else {
                continue;
            };
            let Some(fast) = prepared.score_fast_f64(c) else {
                continue;
            };
            if fast + margin < threshold_min_cos(eff) {
                continue;
            }
            #[allow(clippy::cast_possible_truncation)] // selection score is bounded by [-1, 1]
            retained.push((i, fast as f32));
        }
        let selected = select_screened(&retained, k, 2.0 * margin + Q16_STEP);
        for i in selected {
            let Some(c) = candidates.get(i).and_then(Option::as_ref) else {
                continue;
            };
            let Some(eff) = thresholds[usize::from(c.mask())] else {
                continue;
            };
            let Some(score) = prepared.score_q16(c) else {
                continue;
            };
            if score < eff {
                continue;
            }
            let i32 = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
            scored.push((i32, score));
        }
    } else {
        // Canonical scan on portable/non-SIMD hosts and `GORCA_CPU_DISABLE=all`.
        for (i, c) in candidates.iter().enumerate() {
            if i % 128 == 0 && cancel() {
                return Err(ContentError::Cancelled);
            }
            let Some(c) = c.as_ref() else {
                continue;
            };
            if !filter(i) {
                continue;
            }
            let Some(eff) = thresholds[usize::from(c.mask())] else {
                continue;
            };
            let Some(score) = prepared.score_q16(c) else {
                continue;
            };
            if score < eff {
                continue;
            }
            let i32 = u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?;
            scored.push((i32, score));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(k);
    Ok(scored.into_iter().collect())
}

/// Calibrated-space wrapper around [`knn_fused`]: fails closed when the fused space has no
/// calibrated entry.
///
/// # Errors
/// [`ContentError::Uncalibrated`] or [`knn_fused`] failures.
pub fn knn_fused_calibrated(
    q: &ViewSet,
    candidates: &[Option<ViewSet>],
    table: &SimilarityTable,
    space: SpaceId,
    fuse: &FuseParams,
    filter: &dyn Fn(usize) -> bool,
    cancel: &dyn Fn() -> bool,
) -> Result<SmallVec<[(u32, u16); 16]>, ContentError> {
    let params = table
        .params(space)
        .ok_or(ContentError::Uncalibrated(space))?;
    knn_fused(
        q,
        candidates,
        usize::from(params.kmax),
        params.tau_q16,
        fuse,
        filter,
        cancel,
    )
}

/// Threshold grid as Q16 values.
#[must_use]
pub fn tau_grid_q16() -> Vec<u16> {
    EXTENDED_TAU_GRID_COS
        .iter()
        .map(|&c| q16_from_cosine(c))
        .collect()
}

/// Measured statistics of one `(space, tau_q16, kmax)` candidate on a labelled fixture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationStats {
    /// Space name.
    pub space: &'static str,
    /// Q16 threshold.
    pub tau_q16: u16,
    /// Degree cap.
    pub kmax: u16,
    /// Directed edge count.
    pub edges: u64,
    /// Directed edge density in per-mille.
    pub density_milli: u32,
    /// Number of nodes with zero out-degree.
    pub isolated: u32,
    /// Node count.
    pub nodes: u32,
    /// Median out-degree.
    pub degree_median: u32,
    /// 95th percentile out-degree.
    pub degree_p95: u32,
    /// Maximum out-degree.
    pub degree_max: u32,
    /// Share of edges incident to the top 1% degree nodes (per-mille sum of top degrees / E).
    pub hub_concentration_milli: u32,
    /// Edge precision against labelled related pairs in per-mille.
    pub edge_precision_milli: u32,
    /// Edge recall against labelled related pairs in per-mille.
    pub edge_recall_milli: u32,
    /// F1 of precision/recall in per-mille.
    pub edge_f1_milli: u32,
}

fn round_half_up_ratio(num: u64, den: u64) -> u32 {
    if den == 0 {
        return 0;
    }
    let v = (2 * num + den) / (2 * den);
    u32::try_from(v).unwrap_or(u32::MAX)
}

fn percentile(sorted: &[u32], pct: u32) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len() as u64;
    let idx =
        usize::try_from((u64::from(pct) * n).div_ceil(100).saturating_sub(1)).unwrap_or(usize::MAX);
    sorted[idx.min(sorted.len() - 1)]
}

/// Compute calibration statistics for one explicit parameter set on a fixture.
///
/// # Errors
/// Propagates graph construction failures (invalid params/cancelled) with no cancellation.
pub fn calibration_stats(
    views: &[Option<ViewSet>],
    space: SpaceId,
    tau_q16: u16,
    kmax: u16,
    fuse: &FuseParams,
    label_pairs: &[(u32, u32)],
) -> Result<CalibrationStats, ContentError> {
    let params = SimilarityParams {
        version: SIMILARITY_VERSION,
        space,
        tau_q16,
        kmax,
        mode: SymMode::Directed,
    };
    let graph = build_content_graph(views, &params, fuse, &|_, _| false, &|| false)?;
    let edges = graph.edges();
    let mut present: Vec<u32> = Vec::new();
    for (i, v) in views.iter().enumerate() {
        if v.is_some() {
            present.push(u32::try_from(i).map_err(|_| ContentError::TooManyNodes)?);
        }
    }
    let n = present.len();
    let mut degrees: Vec<u32> = vec![0; n];
    let mut position: BTreeMap<u32, usize> = BTreeMap::new();
    for (pos, &i) in present.iter().enumerate() {
        position.insert(i, pos);
    }
    for e in edges {
        if let Some(&pos) = position.get(&e.from) {
            degrees[pos] += 1;
        }
    }
    degrees.sort_unstable();
    let isolated = u32::try_from(degrees.iter().filter(|&&d| d == 0).count()).unwrap_or(u32::MAX);
    let edge_count = edges.len() as u64;
    let max_edges = if n > 1 {
        (n as u64) * (n as u64 - 1)
    } else {
        0
    };
    let labels: BTreeSet<(u32, u32)> = label_pairs.iter().copied().collect();
    let mut hit = 0u64;
    let mut covered: BTreeSet<(u32, u32)> = BTreeSet::new();
    for e in edges {
        if labels.contains(&(e.from, e.to)) || labels.contains(&(e.to, e.from)) {
            hit += 1;
        }
        covered.insert((e.from, e.to));
        covered.insert((e.to, e.from));
    }
    let recall_hits = labels
        .iter()
        .filter(|(a, b)| covered.contains(&(*a, *b)))
        .count() as u64;
    let precision_milli = round_half_up_ratio(hit * 1000, edge_count);
    let recall_milli = round_half_up_ratio(recall_hits * 1000, labels.len() as u64);
    let f1_milli = if precision_milli + recall_milli > 0 {
        round_half_up_ratio(
            2 * u64::from(precision_milli) * u64::from(recall_milli),
            u64::from(precision_milli) + u64::from(recall_milli),
        )
    } else {
        0
    };
    let k_top = usize::try_from((n as u64).div_ceil(100).max(1)).unwrap_or(1);
    let top_deg: u64 = degrees
        .iter()
        .rev()
        .take(k_top)
        .map(|&d| u64::from(d))
        .sum();
    let hub_milli = round_half_up_ratio(top_deg * 1000, edge_count);
    Ok(CalibrationStats {
        space: space.name(),
        tau_q16,
        kmax,
        edges: edge_count,
        density_milli: round_half_up_ratio(edge_count * 1000, max_edges),
        isolated,
        nodes: u32::try_from(n).unwrap_or(u32::MAX),
        degree_median: percentile(&degrees, 50),
        degree_p95: percentile(&degrees, 95),
        degree_max: degrees.last().copied().unwrap_or(0),
        hub_concentration_milli: hub_milli,
        edge_precision_milli: precision_milli,
        edge_recall_milli: recall_milli,
        edge_f1_milli: f1_milli,
    })
}

/// Calibrate one space over the extended tau grid and kmax grid. Selection: maximum edge F1,
/// tie-break higher precision, then higher tau (fewer low-similarity false edges) and more
/// edges, frozen as `(tau_q16, kmax)` in `similarity.v2`. Fusion candidates use the
/// mask-adjusted effective threshold (§3.4.1) via [`build_content_graph`].
///
/// # Errors
/// Propagates graph construction failures.
pub fn calibrate_space(
    views: &[Option<ViewSet>],
    space: SpaceId,
    fuse: &FuseParams,
    label_pairs: &[(u32, u32)],
) -> Result<(CalibrationStats, Vec<CalibrationStats>), ContentError> {
    let mut rows = Vec::new();
    for &cos in &EXTENDED_TAU_GRID_COS {
        let tau = q16_from_cosine(cos);
        for kmax in KMAX_GRID {
            rows.push(calibration_stats(
                views,
                space,
                tau,
                kmax,
                fuse,
                label_pairs,
            )?);
        }
    }
    let candidates: Vec<&CalibrationStats> = rows.iter().filter(|r| r.kmax == 16).collect();
    let best = candidates
        .into_iter()
        .max_by_key(|r| (r.edge_f1_milli, r.edge_precision_milli, r.tau_q16, r.edges))
        .cloned()
        .ok_or(ContentError::InvalidParams)?;
    Ok((best, rows))
}
