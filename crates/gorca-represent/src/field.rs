// SPDX-License-Identifier: GPL-3.0-or-later
//! Presentation field snapshot and build (ADR-0036 §3, §5.2).
//!
//! `build_field` consumes an existing immutable [`GraphSnapshot`] (GV-1..GV-5) and derives an
//! immutable, deterministic, text-free [`FieldSnapshot`]: per-node requirements, coverage and
//! status; per-edge weight and `psi`; forward and reverse CSR; the precomputed nearest covered
//! alternative; and a summary with per-status node-index lists for the coverage chooser.
//! Pure CPU, no I/O, no tokio, no connector or document types.

use std::ops::Range;
use std::sync::Arc;

use gorca_graph::types::EdgeKind;
use gorca_graph::{GraphScope, GraphSnapshot};
use gorca_model::Epoch;

use crate::alternative::{Alternative, NO_ALTERNATIVE, edge_kind_from_ordinal, precompute};
use crate::math::{CoverageStatus, STATUS_COUNT, classify, endpoint_coverage, phi, psi};
use crate::tables::{
    FieldParams, FieldParamsMeta, REQ_CLASS_COUNT, ReqClass, RequirementTable, WeightTable,
};
use crate::units::{
    CHANNEL_COUNT, FIELD_SCHEMA, Frac16, MAX_CHANNELS, Milli, active_mask, clamp_vector,
};

/// Fixed per-node field record (ADR-0036 §5.2), 16 bytes.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NodeField {
    /// Requirement vector in per-mille `(speech, braille, layout)`; zero for excluded nodes.
    pub req: [u16; CHANNEL_COUNT],
    /// Coverage under the current availability `M_cur` (Frac16); zero for excluded nodes.
    pub phi: u16,
    /// Precomputed covered alternative target; [`NO_ALTERNATIVE`] when none.
    pub alt_target: u32,
    /// [`CoverageStatus`] code.
    pub status: u8,
    /// [`ReqClass`] code.
    pub class: u8,
    /// Alternative hops (`1` or `2`, `0` when none).
    pub alt_hops: u8,
    /// First edge kind ordinal of the alternative path (`0` when none).
    pub alt_kind: u8,
}

const _: () = assert!(std::mem::size_of::<NodeField>() == 16);
const _: () = assert!(MAX_CHANNELS == CHANNEL_COUNT);

/// Minimal per-node identity kept for export/chooser wording (role, depth, redaction bit):
/// 4 bytes per node, no lengths, hashes or text.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NodeIdentity {
    pub role: u16,
    pub depth: u8,
    pub redacted: bool,
}

const _: () = assert!(std::mem::size_of::<NodeIdentity>() == 4);

impl NodeField {
    /// Decoded coverage status (always valid for snapshots built by this crate).
    #[must_use]
    pub fn status_enum(&self) -> Option<CoverageStatus> {
        CoverageStatus::from_code(self.status)
    }

    /// Decoded requirement class.
    #[must_use]
    pub fn class_enum(&self) -> Option<ReqClass> {
        ReqClass::from_code(self.class)
    }

    /// Requirement vector as [`Milli`] values.
    #[must_use]
    pub fn req_vec(&self) -> [Milli; CHANNEL_COUNT] {
        [
            Milli::from_per_mille(self.req[0]),
            Milli::from_per_mille(self.req[1]),
            Milli::from_per_mille(self.req[2]),
        ]
    }

    /// Coverage as [`Frac16`].
    #[must_use]
    pub const fn phi_frac(&self) -> Frac16 {
        Frac16(self.phi)
    }

    /// Precomputed nearest covered alternative, if any.
    #[must_use]
    pub fn alternative(&self) -> Option<Alternative> {
        if self.alt_target == NO_ALTERNATIVE {
            return None;
        }
        let kind = edge_kind_from_ordinal(self.alt_kind)?;
        Some(Alternative {
            target: self.alt_target,
            hops: self.alt_hops,
            kind,
        })
    }
}

/// Grouping order of the "Scope coverage" chooser (ADR-0036 §4.1): Uncovered, Partial,
/// Unknown, Covered; empty categories are omitted by the chooser.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum CoverageCategory {
    Uncovered,
    Partial,
    Unknown,
    Covered,
}

/// Categories in chooser order.
pub const COVERAGE_CATEGORIES: [CoverageCategory; 4] = [
    CoverageCategory::Uncovered,
    CoverageCategory::Partial,
    CoverageCategory::Unknown,
    CoverageCategory::Covered,
];

impl CoverageCategory {
    /// Status represented by this category.
    #[must_use]
    pub const fn status(self) -> CoverageStatus {
        match self {
            CoverageCategory::Uncovered => CoverageStatus::Uncovered,
            CoverageCategory::Partial => CoverageStatus::Partial,
            CoverageCategory::Unknown => CoverageStatus::Unknown,
            CoverageCategory::Covered => CoverageStatus::Covered,
        }
    }

    /// Stable protocol name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            CoverageCategory::Uncovered => "uncovered",
            CoverageCategory::Partial => "partial",
            CoverageCategory::Unknown => "unknown",
            CoverageCategory::Covered => "covered",
        }
    }
}

/// One chooser category with its precomputed node-index slice (node order).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChooserCategory<'a> {
    pub category: CoverageCategory,
    pub status: CoverageStatus,
    pub entries: &'a [u32],
}

/// Counts by status/class and per-status node-index lists (ADR-0036 §5.2). Redacted and
/// excluded-structural nodes appear in the counts but never in the four lists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldSummary {
    pub counts_by_status: [u32; STATUS_COUNT],
    pub counts_by_class: [u32; REQ_CLASS_COUNT],
    pub uncovered: Arc<[u32]>,
    pub partial: Arc<[u32]>,
    pub unknown: Arc<[u32]>,
    pub covered: Arc<[u32]>,
}

impl FieldSummary {
    /// Index list of one chooser category.
    #[must_use]
    pub fn list(&self, category: CoverageCategory) -> &[u32] {
        match category {
            CoverageCategory::Uncovered => &self.uncovered,
            CoverageCategory::Partial => &self.partial,
            CoverageCategory::Unknown => &self.unknown,
            CoverageCategory::Covered => &self.covered,
        }
    }

    /// Page slice of one category: `offset` and `limit` clamped, never panics.
    #[must_use]
    pub fn page(&self, category: CoverageCategory, offset: usize, limit: usize) -> &[u32] {
        let entries = self.list(category);
        if limit == 0 || offset >= entries.len() {
            return &[];
        }
        let end = offset.saturating_add(limit).min(entries.len());
        &entries[offset..end]
    }

    /// All four categories in chooser order with their precomputed lists.
    #[must_use]
    pub fn chooser_categories(&self) -> [ChooserCategory<'_>; 4] {
        COVERAGE_CATEGORIES.map(|category| ChooserCategory {
            category,
            status: category.status(),
            entries: self.list(category),
        })
    }

    /// Number of scored content nodes (Covered + Partial + Uncovered).
    #[must_use]
    pub fn scored_count(&self) -> u32 {
        self.counts_by_status[CoverageStatus::Covered.code() as usize]
            .saturating_add(self.counts_by_status[CoverageStatus::Partial.code() as usize])
            .saturating_add(self.counts_by_status[CoverageStatus::Uncovered.code() as usize])
    }

    /// Total node count across all statuses.
    #[must_use]
    pub fn total_count(&self) -> u32 {
        self.counts_by_status
            .iter()
            .copied()
            .fold(0u32, u32::saturating_add)
    }
}

/// Snapshot metadata (ADR-0036 §4.4, §5.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FieldMeta {
    pub schema: &'static str,
    pub scope: GraphScope,
    pub revision: u64,
    pub epoch: Epoch,
    pub truncated: bool,
    pub params: FieldParamsMeta,
    pub channels_mask: u8,
    pub availability: [u16; CHANNEL_COUNT],
    pub context: [u16; CHANNEL_COUNT],
}

/// Immutable derived presentation field (ADR-0036 §5.2). Nodes are index-aligned with the
/// source [`GraphSnapshot`]; edges are stored sorted `(from, to, kind)` in forward CSR plus a
/// reverse CSR for alternatives.
#[derive(Clone, Debug)]
pub struct FieldSnapshot {
    pub meta: FieldMeta,
    pub nodes: Arc<[NodeField]>,
    /// Per-node role/depth/redaction identity (additive to the ADR sketch's core arrays,
    /// needed for the text-free JSONL export and chooser wording).
    pub identities: Arc<[NodeIdentity]>,
    pub edge_offsets: Arc<[u32]>,
    pub edge_targets: Arc<[u32]>,
    pub edge_kinds: Arc<[EdgeKind]>,
    pub edge_weight: Arc<[u16]>,
    pub edge_psi: Arc<[u16]>,
    /// Reverse CSR: for target `i`, incoming edge indices `rev_edge[rev_offsets[i]..]` from
    /// `rev_sources`.
    pub rev_offsets: Arc<[u32]>,
    pub rev_sources: Arc<[u32]>,
    pub rev_edge: Arc<[u32]>,
    pub summary: FieldSummary,
}

impl FieldSnapshot {
    /// Field metadata (schema, scope, revision, epoch, flags).
    #[must_use]
    pub const fn meta(&self) -> &FieldMeta {
        &self.meta
    }

    /// Scope this field was built for.
    #[must_use]
    pub const fn scope(&self) -> GraphScope {
        self.meta.scope
    }

    /// Source revision stamped in the field.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.meta.revision
    }

    /// Privacy/masking epoch stamped in the field.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.meta.epoch
    }

    /// Whether the source was truncated at the node bound.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.meta.truncated
    }

    /// Active output-channel mask ([`crate::units::ChannelMask`] bits).
    #[must_use]
    pub const fn channels_mask(&self) -> u8 {
        self.meta.channels_mask
    }

    /// Number of nodes in the field.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Number of forward edges in the field.
    #[must_use]
    pub fn edge_count(&self) -> usize {
        self.edge_targets.len()
    }

    /// Node field at an index.
    #[must_use]
    pub fn node(&self, index: u32) -> Option<&NodeField> {
        self.nodes.get(usize::try_from(index).ok()?)
    }

    /// Precomputed nearest covered alternative of a node (only Partial nodes have one under
    /// ADR-0036 r1.1; Covered, Uncovered, Redacted, Unknown and ExcludedStructural always
    /// return `None`).
    #[must_use]
    pub fn alternative(&self, index: u32) -> Option<Alternative> {
        let node = self.node(index)?;
        let alt = node.alternative()?;
        let len = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        (alt.target < len).then_some(alt)
    }

    fn forward_range(&self, index: u32) -> Option<Range<usize>> {
        let i = usize::try_from(index).ok()?;
        if i + 1 >= self.edge_offsets.len() {
            return None;
        }
        let lo = usize::try_from(self.edge_offsets[i]).ok()?;
        let hi = usize::try_from(self.edge_offsets[i + 1]).ok()?;
        let m = self
            .edge_targets
            .len()
            .min(self.edge_kinds.len())
            .min(self.edge_weight.len())
            .min(self.edge_psi.len());
        let lo = lo.min(m);
        let hi = hi.min(m).max(lo);
        Some(lo..hi)
    }

    /// Outgoing edges of a node: `(target, kind, weight, psi)`.
    pub fn outgoing(&self, index: u32) -> impl Iterator<Item = (u32, EdgeKind, u16, u16)> + '_ {
        let range = self.forward_range(index);
        range.into_iter().flat_map(move |r| {
            (r.start..r.end).map(move |e| {
                (
                    self.edge_targets[e],
                    self.edge_kinds[e],
                    self.edge_weight[e],
                    self.edge_psi[e],
                )
            })
        })
    }

    /// Incoming edges of a target: `(source, forward_edge_index)`.
    pub fn incoming(&self, target: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        let range = usize::try_from(target).ok().and_then(|t| {
            if t + 1 >= self.rev_offsets.len() {
                return None;
            }
            let lo = usize::try_from(self.rev_offsets[t]).ok()?;
            let hi = usize::try_from(self.rev_offsets[t + 1]).ok()?;
            let m = self.rev_sources.len().min(self.rev_edge.len());
            let lo = lo.min(m);
            let hi = hi.min(m).max(lo);
            Some(lo..hi)
        });
        range.into_iter().flat_map(move |r| {
            (r.start..r.end).map(move |e| (self.rev_sources[e], self.rev_edge[e]))
        })
    }
}

/// Build the derived presentation field from an existing graph snapshot (ADR-0036 §3, §5.2).
///
/// The snapshot has already applied X-5/X-6/X-7/X-10/X-11 redaction; redacted nodes keep their
/// role/structure in the field counts and JSONL export but carry zero requirements, zero `phi`,
/// no status list entry and `psi = 0` on every incident edge. `availability` is clamped to
/// per-mille `0..=1000`; `M_cur` is derived from it. No floating point is used.
#[must_use]
pub fn build_field(
    graph: &GraphSnapshot,
    availability: [Milli; CHANNEL_COUNT],
    context: [Milli; CHANNEL_COUNT],
    params: &FieldParams,
) -> FieldSnapshot {
    build_field_inner(graph, availability, context, params, &|| false)
        .unwrap_or_else(|| empty_field(graph, availability, context, params))
}

/// [`build_field`] with a cooperative cancellation check every 256 nodes and edges (ADR-0036
/// §5.3). Returns `None` when `cancel()` reports true; the checked loop is off the Reader.
#[must_use]
pub fn build_field_with_cancel(
    graph: &GraphSnapshot,
    availability: [Milli; CHANNEL_COUNT],
    context: [Milli; CHANNEL_COUNT],
    params: &FieldParams,
    cancel: &dyn Fn() -> bool,
) -> Option<FieldSnapshot> {
    build_field_inner(graph, availability, context, params, cancel)
}

/// Total fallback for an uncancellable build (never reached: the closure returns false). It
/// keeps `build_field` panic-free; all metadata and empty CSR arrays stay valid.
fn empty_field(
    graph: &GraphSnapshot,
    availability: [Milli; CHANNEL_COUNT],
    context: [Milli; CHANNEL_COUNT],
    params: &FieldParams,
) -> FieldSnapshot {
    let avail = clamp_vector(&availability);
    let ctx = clamp_vector(&context);
    let m_cur = active_mask(&avail);
    FieldSnapshot {
        meta: FieldMeta {
            schema: FIELD_SCHEMA,
            scope: graph.scope,
            revision: graph.revision,
            epoch: graph.epoch,
            truncated: graph.truncated,
            params: FieldParamsMeta::new(params),
            channels_mask: m_cur.bits(),
            availability: [
                avail[0].clamped_value(),
                avail[1].clamped_value(),
                avail[2].clamped_value(),
            ],
            context: [
                ctx[0].clamped_value(),
                ctx[1].clamped_value(),
                ctx[2].clamped_value(),
            ],
        },
        nodes: Arc::from(Vec::<NodeField>::new()),
        identities: Arc::from(Vec::<NodeIdentity>::new()),
        edge_offsets: Arc::from(vec![0u32]),
        edge_targets: Arc::from(Vec::<u32>::new()),
        edge_kinds: Arc::from(Vec::<EdgeKind>::new()),
        edge_weight: Arc::from(Vec::<u16>::new()),
        edge_psi: Arc::from(Vec::<u16>::new()),
        rev_offsets: Arc::from(vec![0u32]),
        rev_sources: Arc::from(Vec::<u32>::new()),
        rev_edge: Arc::from(Vec::<u32>::new()),
        summary: FieldSummary {
            counts_by_status: [0u32; STATUS_COUNT],
            counts_by_class: [0u32; REQ_CLASS_COUNT],
            uncovered: Arc::from(Vec::<u32>::new()),
            partial: Arc::from(Vec::<u32>::new()),
            unknown: Arc::from(Vec::<u32>::new()),
            covered: Arc::from(Vec::<u32>::new()),
        },
    }
}

fn build_field_inner(
    graph: &GraphSnapshot,
    availability: [Milli; CHANNEL_COUNT],
    context: [Milli; CHANNEL_COUNT],
    params: &FieldParams,
    cancel: &dyn Fn() -> bool,
) -> Option<FieldSnapshot> {
    if cancel() {
        return None;
    }
    let effective = params.sanitized();
    let avail = clamp_vector(&availability);
    let ctx = clamp_vector(&context);
    let m_cur = active_mask(&avail);
    let req_table = RequirementTable::v1();
    let weight_table = WeightTable::v1();

    let limit = usize::try_from(u32::MAX).unwrap_or(usize::MAX);
    let total_nodes = graph.nodes.len();
    let n = total_nodes.min(limit);

    let mut nodes: Vec<NodeField> = Vec::with_capacity(n);
    let mut identities: Vec<NodeIdentity> = Vec::with_capacity(n);
    let mut counts_by_status = [0u32; STATUS_COUNT];
    let mut counts_by_class = [0u32; REQ_CLASS_COUNT];
    let mut covered: Vec<u32> = Vec::new();
    let mut partial: Vec<u32> = Vec::new();
    let mut uncovered: Vec<u32> = Vec::new();
    let mut unknown: Vec<u32> = Vec::new();

    for (i, features) in graph.nodes.iter().take(n).enumerate() {
        if i % 256 == 0 && cancel() {
            return None;
        }
        let classified = classify(features, &avail, &ctx, effective.theta, &req_table);
        let index = u32::try_from(i).unwrap_or(u32::MAX);
        let status_code = classified.status.code();
        let class_code = classified.class.code();
        counts_by_status[usize::from(status_code)] =
            counts_by_status[usize::from(status_code)].saturating_add(1);
        counts_by_class[usize::from(class_code)] =
            counts_by_class[usize::from(class_code)].saturating_add(1);
        match classified.status {
            CoverageStatus::Covered => covered.push(index),
            CoverageStatus::Partial => partial.push(index),
            CoverageStatus::Uncovered => uncovered.push(index),
            CoverageStatus::Unknown => unknown.push(index),
            CoverageStatus::ExcludedStructural | CoverageStatus::Redacted => {}
        }
        identities.push(NodeIdentity {
            role: features.role,
            depth: features.depth,
            redacted: features.redacted,
        });
        nodes.push(NodeField {
            req: [
                classified.req[0].clamped_value(),
                classified.req[1].clamped_value(),
                classified.req[2].clamped_value(),
            ],
            phi: classified.phi.0,
            alt_target: NO_ALTERNATIVE,
            status: status_code,
            class: class_code,
            alt_hops: 0,
            alt_kind: 0,
        });
    }

    // Forward CSR, preserving the snapshot's deterministic `(from, target, kind)` order and
    // skipping any malformed out-of-range edge defensively.
    let edge_total = graph
        .edge_offsets
        .last()
        .copied()
        .map_or(0, |v| usize::try_from(v).unwrap_or(0))
        .min(graph.edge_targets.len());
    let mut edge_offsets: Vec<u32> = Vec::with_capacity(n + 1);
    let mut edge_targets: Vec<u32> = Vec::with_capacity(edge_total);
    let mut edge_kinds: Vec<EdgeKind> = Vec::with_capacity(edge_total);
    let mut edge_weight: Vec<u16> = Vec::with_capacity(edge_total);
    let mut edge_psi: Vec<u16> = Vec::with_capacity(edge_total);

    for i in 0..n {
        if i % 256 == 0 && cancel() {
            return None;
        }
        edge_offsets.push(u32::try_from(edge_targets.len()).unwrap_or(u32::MAX));
        let (lo, hi) = if i + 1 < graph.edge_offsets.len() {
            let lo = usize::try_from(graph.edge_offsets[i]).unwrap_or(0);
            let hi = usize::try_from(graph.edge_offsets[i + 1]).unwrap_or(lo);
            (
                lo.min(edge_total),
                hi.min(edge_total).max(lo.min(edge_total)),
            )
        } else {
            (0, 0)
        };
        for e in lo..hi {
            let Some(&target) = graph.edge_targets.get(e) else {
                continue;
            };
            let Some(&kind) = graph.edge_kinds.get(e) else {
                continue;
            };
            let t = match usize::try_from(target) {
                Ok(t) if t < n => t,
                _ => continue,
            };
            let w = weight_table.edge_weight(kind, &graph.nodes[i], &graph.nodes[t]);
            let status_i =
                CoverageStatus::from_code(nodes[i].status).unwrap_or(CoverageStatus::Redacted);
            let status_t =
                CoverageStatus::from_code(nodes[t].status).unwrap_or(CoverageStatus::Redacted);
            let ci = endpoint_coverage(status_i, Frac16(nodes[i].phi));
            let cj = endpoint_coverage(status_t, Frac16(nodes[t].phi));
            let edge_acc = psi(ci, cj, w);
            edge_targets.push(target);
            edge_kinds.push(kind);
            edge_weight.push(w.0);
            edge_psi.push(edge_acc.0);
        }
    }
    edge_offsets.push(u32::try_from(edge_targets.len()).unwrap_or(u32::MAX));

    // Reverse CSR over the forward edges.
    let m = edge_targets.len();
    let mut rev_counts: Vec<u32> = vec![0; n];
    for &target in &edge_targets {
        if let Some(count) = rev_counts.get_mut(usize::try_from(target).unwrap_or(usize::MAX)) {
            *count = count.saturating_add(1);
        }
    }
    let mut rev_offsets: Vec<u32> = Vec::with_capacity(n + 1);
    let mut running = 0u32;
    rev_offsets.push(0);
    for count in &rev_counts {
        running = running.saturating_add(*count);
        rev_offsets.push(running);
    }
    let mut cursor: Vec<u32> = rev_offsets[..n].to_vec();
    let mut rev_sources: Vec<u32> = vec![0; m];
    let mut rev_edge: Vec<u32> = vec![0; m];
    for i in 0..n {
        let Some(range) = nodes_range(&edge_offsets, i, m) else {
            continue;
        };
        let source = u32::try_from(i).unwrap_or(u32::MAX);
        for e in range {
            let target = usize::try_from(edge_targets[e]).unwrap_or(usize::MAX);
            let Some(pos_slot) = cursor.get_mut(target) else {
                continue;
            };
            let pos = usize::try_from(*pos_slot).unwrap_or(usize::MAX);
            *pos_slot = pos_slot.saturating_add(1);
            if let (Some(s), Some(edge)) = (rev_sources.get_mut(pos), rev_edge.get_mut(pos)) {
                *s = source;
                *edge = u32::try_from(e).unwrap_or(u32::MAX);
            }
        }
    }

    if cancel() {
        return None;
    }
    // Alternative precompute (<= 2 hops; ADR-0036 r1.1: only Partial nodes store a
    // result, every other status stays NO_ALTERNATIVE even beside a Covered node).
    let best = precompute(
        &nodes,
        &edge_offsets,
        &edge_targets,
        &edge_kinds,
        &edge_psi,
        &weight_table,
        effective.max_hops,
        cancel,
    )?;
    for (i, node) in nodes.iter_mut().enumerate() {
        let status = CoverageStatus::from_code(node.status);
        if status != Some(CoverageStatus::Partial) {
            node.alt_target = crate::alternative::NO_ALTERNATIVE;
            node.alt_hops = 0;
            node.alt_kind = 0;
            continue;
        }
        let Some(candidate) = best.get(i).and_then(|b| *b) else {
            continue;
        };
        if candidate.hops == 0 || candidate.hops > crate::units::MAX_ALT_HOPS {
            continue;
        }
        if usize::try_from(candidate.target).unwrap_or(usize::MAX) >= n {
            continue;
        }
        if usize::try_from(candidate.target).unwrap_or(usize::MAX) == i {
            continue;
        }
        node.alt_target = candidate.target;
        node.alt_hops = candidate.hops;
        node.alt_kind = candidate.first_kind;
    }

    let summary = FieldSummary {
        counts_by_status,
        counts_by_class,
        uncovered: uncovered.into(),
        partial: partial.into(),
        unknown: unknown.into(),
        covered: covered.into(),
    };
    let meta = FieldMeta {
        schema: FIELD_SCHEMA,
        scope: graph.scope,
        revision: graph.revision,
        epoch: graph.epoch,
        truncated: graph.truncated || n < total_nodes,
        params: FieldParamsMeta::new(params),
        channels_mask: m_cur.bits(),
        availability: [
            avail[0].clamped_value(),
            avail[1].clamped_value(),
            avail[2].clamped_value(),
        ],
        context: [
            ctx[0].clamped_value(),
            ctx[1].clamped_value(),
            ctx[2].clamped_value(),
        ],
    };

    Some(FieldSnapshot {
        meta,
        nodes: nodes.into(),
        identities: identities.into(),
        edge_offsets: edge_offsets.into(),
        edge_targets: edge_targets.into(),
        edge_kinds: edge_kinds.into(),
        edge_weight: edge_weight.into(),
        edge_psi: edge_psi.into(),
        rev_offsets: rev_offsets.into(),
        rev_sources: rev_sources.into(),
        rev_edge: rev_edge.into(),
        summary,
    })
}

fn nodes_range(offsets: &[u32], index: usize, max: usize) -> Option<Range<usize>> {
    if index + 1 >= offsets.len() {
        return None;
    }
    let lo = usize::try_from(offsets[index]).ok()?.min(max);
    let hi = usize::try_from(offsets[index + 1]).ok()?.min(max).max(lo);
    Some(lo..hi)
}

/// Coverage of one node under explicit channel subset `M` (used when recomputing candidate
/// subsets for the diagnostic; reads only the node's stored requirement vector).
#[must_use]
pub(crate) fn node_phi_under(
    node: &NodeField,
    availability: [Milli; CHANNEL_COUNT],
    context: [Milli; CHANNEL_COUNT],
    mask: crate::units::ChannelMask,
) -> Frac16 {
    let r = node.req_vec();
    phi(&r, &availability, &context, mask)
}
