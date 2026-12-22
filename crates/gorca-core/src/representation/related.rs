// SPDX-License-Identifier: GPL-3.0-or-later
//! Related index, eligibility-driven encoding and weighted-RRF ranking (ADR-0036 §3.8, §5.2).
//!
//! The worker builds this from a live `ScopeSource`: eligible blocks get a `ContentKey` and
//! `HashNgramV1` text (D=256) and structure (D=64) vectors after the pure privacy policy has
//! accepted them; vectors live only in the RAM `FeatureStore` + shared-buffer `ExactF32`
//! indexes. Ranking uses three lists (text cosine, structure cosine, <=2-hop graph proximity
//! with `psi > 0`) fused by weighted reciprocal rank (1.0/0.5/0.25, K=60, f64 fixed order,
//! ties by node index). No labels, raw text, scores or keys leave the index.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gorca_features::{
    CandidateOutcome, DefaultPrivacyPolicy, EncodedViews, Exclusion, FeatureStore,
    HASH_NGRAM_STRUCT, HASH_NGRAM_TEXT, HmacSha256, SessionKey, encode_candidate,
};
use gorca_graph::{GraphKeys, GraphScope};
use gorca_model::Epoch;
use gorca_model::fact::ContentKey;
use gorca_represent::tables::FieldParams;
use gorca_represent::units::{Milli, RRF_K, RRF_WEIGHTS_MILLI};
use gorca_vector::{ExactF32, ItemId};

use super::worker::build_graph_from_source;
use super::{FieldKey, ReprCounters, ReprError, ScopeNodeRef, ScopeSource};
use crate::review::cursor::ReviewNode;

/// Interactive deadline of one warm related query (ADR-0036 §5.3).
pub const RELATED_QUERY_DEADLINE: Duration = Duration::from_millis(50);
/// Bulk deadline of one related index build per scope (ADR-0036 §5.3).
pub const RELATED_BUILD_DEADLINE: Duration = Duration::from_millis(800);

/// Cache key of one immutable related index: scope, live revision, privacy epoch and the same
/// availability/context/table fingerprint as the field key (proximity depends on phi/psi, which
/// depend on availability; ADR-0036 §5.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct RelatedKey {
    pub scope: GraphScope,
    pub revision: u64,
    pub epoch: Epoch,
    pub avail_mask: u8,
    pub availability: [u16; 3],
    pub context: [u16; 3],
    pub params_version: &'static str,
}

impl RelatedKey {
    /// Derive the related key from a field key, including availability/context and version.
    #[must_use]
    pub fn from_field(key: &FieldKey) -> Self {
        Self {
            scope: key.scope,
            revision: key.revision,
            epoch: key.epoch,
            avail_mask: key.avail_mask,
            availability: key.availability,
            context: key.context,
            params_version: key.params_version,
        }
    }
}

/// Query result of one current block: ranked candidate node indexes (no scores).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RelatedRanking {
    pub indices: Vec<u32>,
    pub partial: bool,
    /// The current block had no eligible text vector (or was outside the index).
    pub absent: bool,
}

/// Per-node mapping into the unique content-key slots of one related index.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RelatedNode {
    pub text: Option<u32>,
    pub structure: Option<u32>,
}

/// Immutable per-scope related index (ADR-0036 §5.2). Holds shared unit vectors in a RAM
/// [`FeatureStore`] and the matching `ExactF32` indexes; no raw text or labels are stored.
pub struct RelatedIndex {
    pub key: RelatedKey,
    pub targets: Arc<[ScopeNodeRef]>,
    pub nodes: Arc<[RelatedNode]>,
    pub text_keys: Arc<[ContentKey]>,
    pub struct_keys: Arc<[ContentKey]>,
    text_index: ExactF32,
    struct_index: ExactF32,
    store: FeatureStore,
    proximity: Arc<[Vec<(u32, u16)>]>,
    partial: bool,
    /// Full charged heap cost: feature store + side tables + exact-index map overhead.
    accounted_bytes: usize,
}

impl std::fmt::Debug for RelatedIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelatedIndex")
            .field("scope", &self.key.scope)
            .field("revision", &self.key.revision)
            .field("nodes", &self.nodes.len())
            .field("text_keys", &self.text_keys.len())
            .field("struct_keys", &self.struct_keys.len())
            .field("bytes", &self.accounted_bytes)
            .field("partial", &self.partial)
            .finish_non_exhaustive()
    }
}

impl RelatedIndex {
    /// Whether the index is partial (store cap or a truncated scope snapshot).
    #[must_use]
    pub const fn is_partial(&self) -> bool {
        self.partial
    }

    /// Full charged bytes (store + side tables + exact-index maps) against the 96 MiB cache budget.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.accounted_bytes
    }

    /// Feature-store bytes only (the hard-capped vector/posting budget; full cache accounting is
    /// [`Self::bytes`]).
    #[must_use]
    pub fn store_bytes(&self) -> usize {
        self.store.bytes()
    }

    /// Number of unique feature vectors stored.
    #[must_use]
    pub fn vector_entries(&self) -> usize {
        self.store.len()
    }

    /// Scope node reference at one graph node index.
    #[must_use]
    pub fn target(&self, index: u32) -> Option<ScopeNodeRef> {
        self.targets.get(usize::try_from(index).ok()?).copied()
    }

    /// Graph node index of a live review target.
    #[must_use]
    pub fn index_of(&self, node: ReviewNode) -> Option<u32> {
        self.targets
            .iter()
            .position(|t| t.node == node)
            .and_then(|i| u32::try_from(i).ok())
    }

    /// Whether the block at `index` has an eligible text vector.
    #[must_use]
    pub fn has_text(&self, index: u32) -> bool {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.nodes.get(i))
            .is_some_and(|n| n.text.is_some())
    }

    fn candidate(&self, node_index: u32, query_slot: u32) -> bool {
        usize::try_from(node_index)
            .ok()
            .and_then(|i| self.nodes.get(i))
            .and_then(|n| n.text)
            .is_some_and(|slot| slot != query_slot)
    }

    /// Rank related candidate blocks for graph node `current` (ADR-0036 §3.8 R4a).
    #[must_use]
    pub fn rank(&self, current: u32) -> RelatedRanking {
        self.rank_cancelable(current, None)
            .unwrap_or_else(|_| RelatedRanking {
                indices: Vec::new(),
                partial: self.partial,
                absent: true,
            })
    }

    fn rank_cancelable(
        &self,
        current: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<RelatedRanking, ReprError> {
        let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        if cancelled() {
            return Err(ReprError::Canceled);
        }
        let n = self.nodes.len();
        let partial = self.partial;
        let Some(current_usize) = usize::try_from(current).ok().filter(|&i| i < n) else {
            return Ok(RelatedRanking {
                indices: Vec::new(),
                partial,
                absent: true,
            });
        };
        let Some(query_slot) = self.nodes[current_usize].text else {
            return Ok(RelatedRanking {
                indices: Vec::new(),
                partial,
                absent: true,
            });
        };
        let Some(q_text) = self.text_index.vector(ItemId(query_slot)) else {
            return Ok(RelatedRanking {
                indices: Vec::new(),
                partial,
                absent: true,
            });
        };
        let mut text_rank = vec![0u32; n];
        let mut struct_rank = vec![0u32; n];
        let mut graph_rank = vec![0u32; n];

        // (1) Text cosine list over unique text keys, expanded postings after ranking.
        let text_filter = |id: ItemId| id.0 != query_slot;
        let Some(text_hits) =
            self.text_index
                .knn_cancelled(&q_text, self.text_keys.len(), &text_filter, cancel)
        else {
            return Err(ReprError::Canceled);
        };
        let mut rank = 1u32;
        for (id, _) in text_hits {
            if cancelled() {
                return Err(ReprError::Canceled);
            }
            let Some(&key) = self.text_keys.get(id.0 as usize) else {
                continue;
            };
            for &node_index in self.store.postings(key) {
                if self.candidate(node_index, query_slot)
                    && self.nodes.get(node_index as usize).and_then(|n| n.text) == Some(id.0)
                    && text_rank.get_mut(node_index as usize).is_some_and(|slot| {
                        if *slot == 0 {
                            *slot = rank;
                            true
                        } else {
                            false
                        }
                    })
                {
                    rank = rank.saturating_add(1);
                }
            }
        }

        // (2) Structure cosine list over unique structure keys, filter before ranking.
        if let Some(query_struct) = self.nodes[current_usize]
            .structure
            .and_then(|slot| self.struct_index.vector(ItemId(slot)))
        {
            let mut ok = vec![false; self.struct_keys.len()];
            for (slot, &key) in self.struct_keys.iter().enumerate() {
                if slot.is_multiple_of(1024) && cancelled() {
                    return Err(ReprError::Canceled);
                }
                let slot_u32 = u32::try_from(slot).unwrap_or(u32::MAX);
                ok[slot] = self.store.postings(key).iter().any(|&node_index| {
                    self.candidate(node_index, query_slot)
                        && self
                            .nodes
                            .get(node_index as usize)
                            .and_then(|n| n.structure)
                            == Some(slot_u32)
                });
            }
            let struct_filter = |id: ItemId| ok.get(id.0 as usize).copied().unwrap_or(false);
            let Some(struct_hits) = self.struct_index.knn_cancelled(
                &query_struct,
                self.struct_keys.len(),
                &struct_filter,
                cancel,
            ) else {
                return Err(ReprError::Canceled);
            };
            let mut rank = 1u32;
            for (id, _) in struct_hits {
                if cancelled() {
                    return Err(ReprError::Canceled);
                }
                let Some(&key) = self.struct_keys.get(id.0 as usize) else {
                    continue;
                };
                for &node_index in self.store.postings(key) {
                    if self.candidate(node_index, query_slot)
                        && self
                            .nodes
                            .get(node_index as usize)
                            .and_then(|n| n.structure)
                            == Some(id.0)
                        && struct_rank
                            .get_mut(node_index as usize)
                            .is_some_and(|slot| {
                                if *slot == 0 {
                                    *slot = rank;
                                    true
                                } else {
                                    false
                                }
                            })
                    {
                        rank = rank.saturating_add(1);
                    }
                }
            }
        }

        // (3) Graph proximity <= 2 hops on the undirected overlay with psi > 0.
        let mut best: Vec<Option<(u8, u16)>> = vec![None; n];
        let cur = current_usize;
        if let Some(adj) = self.proximity.get(cur) {
            for &(mid, psi1) in adj {
                if cancelled() {
                    return Err(ReprError::Canceled);
                }
                let mid_usize = mid as usize;
                if mid_usize >= n || mid_usize == cur {
                    continue;
                }
                if self.candidate(mid, query_slot) {
                    match &mut best[mid_usize] {
                        Some((1, old)) if *old >= psi1 => {}
                        _ => best[mid_usize] = Some((1, psi1)),
                    }
                }
                if let Some(adj2) = self.proximity.get(mid_usize) {
                    for &(target, psi2) in adj2 {
                        let target_usize = target as usize;
                        if target_usize >= n || target_usize == cur {
                            continue;
                        }
                        if !self.candidate(target, query_slot) {
                            continue;
                        }
                        let path_psi = psi1.min(psi2);
                        match best[target_usize] {
                            Some((1, _)) => {}
                            Some((2, old)) if old >= path_psi => {}
                            _ => best[target_usize] = Some((2, path_psi)),
                        }
                    }
                }
            }
        }
        let mut proximity: Vec<(u8, u16, u32)> = best
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                b.and_then(|(hops, psi)| u32::try_from(i).ok().map(|idx| (hops, psi, idx)))
            })
            .collect();
        proximity.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (i, &(_, _, node)) in proximity.iter().enumerate() {
            graph_rank[node as usize] = u32::try_from(i).unwrap_or(u32::MAX).saturating_add(1);
        }

        // Weighted reciprocal rank fusion, fixed sum order in f64, ties by node index.
        let weights = [
            f64::from(RRF_WEIGHTS_MILLI[0]) / 1000.0,
            f64::from(RRF_WEIGHTS_MILLI[1]) / 1000.0,
            f64::from(RRF_WEIGHTS_MILLI[2]) / 1000.0,
        ];
        let k = f64::from(RRF_K);
        let mut candidates: Vec<u32> = (0..n)
            .filter(|&i| self.nodes[i].text.is_some_and(|slot| slot != query_slot))
            .filter_map(|i| u32::try_from(i).ok())
            .collect();
        candidates.sort_unstable();
        let mut scored: Vec<(u32, f64)> = Vec::with_capacity(candidates.len());
        for (i, node) in candidates.into_iter().enumerate() {
            if i.is_multiple_of(1024) && cancelled() {
                return Err(ReprError::Canceled);
            }
            let idx = node as usize;
            let mut score = 0.0f64;
            if text_rank[idx] > 0 {
                score += weights[0] / (k + f64::from(text_rank[idx]));
            }
            if struct_rank[idx] > 0 {
                score += weights[1] / (k + f64::from(struct_rank[idx]));
            }
            if graph_rank[idx] > 0 {
                score += weights[2] / (k + f64::from(graph_rank[idx]));
            }
            scored.push((node, score));
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(RelatedRanking {
            indices: scored.into_iter().map(|(node, _)| node).collect(),
            partial,
            absent: false,
        })
    }
}

/// Build one related index from a live source on the calling blocking thread with an explicit
/// feature-store byte budget (tests exercise the partial-index path with a small budget;
/// production always uses the 96 MiB hard cap). Checks cancellation every 256 nodes and
/// validates revision/epoch before and after.
#[allow(clippy::too_many_arguments, clippy::needless_range_loop)]
pub(crate) fn build_related_index_with_budget(
    source: &ScopeSource,
    key: &FieldKey,
    params: &FieldParams,
    keys: GraphKeys,
    session: &SessionKey,
    cancel: &AtomicBool,
    counters: &ReprCounters,
    current: Option<ReviewNode>,
    store_budget: usize,
) -> Result<(RelatedIndex, Option<(u32, RelatedRanking)>), ReprError> {
    let (graph, targets) = build_graph_from_source(source, key, params, keys, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(ReprError::Canceled);
    }
    let availability = [
        Milli::from_per_mille(key.availability[0]),
        Milli::from_per_mille(key.availability[1]),
        Milli::from_per_mille(key.availability[2]),
    ];
    let context = [
        Milli::from_per_mille(key.context[0]),
        Milli::from_per_mille(key.context[1]),
        Milli::from_per_mille(key.context[2]),
    ];
    let check = || cancel.load(Ordering::Relaxed);
    let Some(field) =
        gorca_represent::build_field_with_cancel(&graph, availability, context, params, &check)
    else {
        return Err(ReprError::Canceled);
    };
    let n = graph.nodes.len();
    let mut adjacency: Vec<Vec<(u32, u16)>> = vec![Vec::new(); n];
    for i in 0..n {
        if i % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(ReprError::Canceled);
        }
        let Ok(node_index) = u32::try_from(i) else {
            break;
        };
        for (to, _kind, _weight, psi) in field.outgoing(node_index) {
            let to_usize = to as usize;
            if psi == 0 || to_usize >= n || to_usize == i {
                continue;
            }
            adjacency[i].push((to, psi));
            adjacency[to_usize].push((node_index, psi));
        }
    }
    for list in &mut adjacency {
        list.sort_unstable_by_key(|&(to, _)| to);
        let mut dedup: Vec<(u32, u16)> = Vec::with_capacity(list.len());
        for &(to, psi) in list.iter() {
            if let Some(last) = dedup.last_mut()
                && last.0 == to
            {
                last.1 = last.1.max(psi);
                continue;
            }
            dedup.push((to, psi));
        }
        *list = dedup;
    }

    // Graph parent/editable propagation (X-3): an editable node or any descendant of an
    // editable root excludes content text in the policy.
    let mut parents: Vec<Option<u32>> = vec![None; n];
    for i in 0..n {
        if i % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(ReprError::Canceled);
        }
        let Ok(node_index) = u32::try_from(i) else {
            break;
        };
        for (to, kind) in graph.edges_of(node_index) {
            if kind == gorca_graph::EdgeKind::Child
                && let Ok(t) = usize::try_from(to)
                && t < n
            {
                parents[t] = Some(node_index);
            }
        }
    }
    let self_editable: Vec<bool> = graph
        .nodes
        .iter()
        .map(|nf| nf.flags & (1 << 12) != 0)
        .collect();
    let mut editable_ancestor = vec![false; n];
    for i in 0..n {
        if i % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(ReprError::Canceled);
        }
        let mut p = parents[i];
        let mut steps = 0usize;
        while let Some(parent) = p {
            let pi = parent as usize;
            if pi >= n || steps > 4096 {
                break;
            }
            if self_editable[pi] {
                editable_ancestor[i] = true;
                break;
            }
            if pi < i && editable_ancestor[pi] {
                editable_ancestor[i] = true;
                break;
            }
            p = parents[pi];
            steps += 1;
        }
    }

    let mut builder = RelatedBuilder {
        session,
        counters,
        store: FeatureStore::new_metadata_only(store_budget),
        text_index: ExactF32::new(HASH_NGRAM_TEXT.dim),
        struct_index: ExactF32::new(HASH_NGRAM_STRUCT.dim),
        text_keys: Vec::new(),
        struct_keys: Vec::new(),
        text_slots: BTreeMap::new(),
        struct_slots: BTreeMap::new(),
        nodes: vec![RelatedNode::default(); n],
        partial: graph.truncated,
    };

    if graph.scope != key.scope {
        return Err(ReprError::Internal);
    }
    let doc_snapshot = match source {
        ScopeSource::Document(doc, read, meta) => {
            if GraphScope::Document(*doc) != key.scope {
                return Err(ReprError::Stale);
            }
            let snapshot = read.snapshot();
            if snapshot.revision() != key.revision {
                return Err(ReprError::Stale);
            }
            Some((snapshot, *meta))
        }
        ScopeSource::Surface(_, _) | ScopeSource::Desktop(_) | ScopeSource::Fixture(_, _) => None,
    };
    let mirror_handles: Vec<(gorca_model::NodeKey, gorca_mirror::MirrorHandle)> = match source {
        ScopeSource::Surface(surface, handle) => vec![(*surface, handle.clone())],
        ScopeSource::Desktop(parts) => parts.clone(),
        ScopeSource::Document(_, _, _) | ScopeSource::Fixture(_, _) => Vec::new(),
    };

    for i in 0..n {
        if i % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(ReprError::Canceled);
        }
        let nf = &graph.nodes[i];
        if nf.redacted {
            // Never read raw text of a redacted/secret node (PR-1/X-5/X-6/X-10/X-11).
            continue;
        }
        let leaf = nf.child_count == 0;
        let target = targets.get(i).copied();
        let raw = match source {
            ScopeSource::Document(_, _, _) => match target.map(|t| t.node) {
                Some(ReviewNode::Doc { node, .. }) => doc_snapshot
                    .as_ref()
                    .and_then(|(snapshot, meta)| raw_doc_for(snapshot, node, leaf, *meta)),
                _ => None,
            },
            ScopeSource::Surface(_, _) | ScopeSource::Desktop(_) => {
                let Some(ReviewNode::Node(node_key)) = target.map(|t| t.node) else {
                    counters.keys_blocked.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                let surface = match target {
                    Some(t) => match t.scope {
                        GraphScope::Surface(s) => Some(s),
                        GraphScope::Document(_) | GraphScope::Desktop => None,
                    },
                    None => None,
                };
                let handle = surface.and_then(|s| {
                    mirror_handles
                        .iter()
                        .find(|(surface_key, _)| *surface_key == s)
                        .map(|(_, h)| h)
                });
                match handle {
                    Some(handle) => raw_mirror_for(handle, node_key, leaf),
                    None => None,
                }
            }
            ScopeSource::Fixture(_, _) => None,
        };
        let Some(raw) = raw else {
            counters.keys_blocked.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        if !builder.add_node(i, nf, &raw, editable_ancestor[i]) {
            break;
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(ReprError::Canceled);
    }
    if source.revision() != key.revision {
        return Err(ReprError::Stale);
    }
    let partial = builder.partial || builder.store.partial();
    let store_bytes = builder.store.bytes();
    let store_len = builder.store.len();
    let proximity: Arc<[Vec<(u32, u16)>]> = adjacency.into();
    let accounted_bytes = store_bytes
        .saturating_add(
            targets
                .len()
                .saturating_mul(std::mem::size_of::<ScopeNodeRef>()),
        )
        .saturating_add(
            builder
                .nodes
                .len()
                .saturating_mul(std::mem::size_of::<RelatedNode>()),
        )
        .saturating_add(
            builder
                .text_keys
                .len()
                .saturating_add(builder.struct_keys.len())
                .saturating_mul(std::mem::size_of::<ContentKey>()),
        )
        .saturating_add(builder.text_index.overhead_bytes())
        .saturating_add(builder.struct_index.overhead_bytes())
        .saturating_add(
            proximity
                .len()
                .saturating_mul(std::mem::size_of::<Vec<(u32, u16)>>()),
        )
        .saturating_add(proximity.iter().fold(0usize, |acc, list| {
            acc.saturating_add(
                list.capacity()
                    .saturating_mul(std::mem::size_of::<(u32, u16)>()),
            )
        }));
    let index = RelatedIndex {
        key: RelatedKey::from_field(key),
        targets: targets.into(),
        nodes: builder.nodes.into(),
        text_keys: builder.text_keys.into(),
        struct_keys: builder.struct_keys.into(),
        text_index: builder.text_index,
        struct_index: builder.struct_index,
        store: builder.store,
        proximity,
        partial,
        accounted_bytes,
    };
    counters.vector_entries.store(
        u64::try_from(store_len).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    counters.vector_bytes.store(
        u64::try_from(store_bytes).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    let query = current.and_then(|node| {
        let idx = index.index_of(node)?;
        Some((idx, index.rank(idx)))
    });
    Ok((index, query))
}

/// Small helper to keep the document branch readable without touching raw secret nodes.
fn raw_doc_for(
    snapshot: &gorca_doc::web::WebDoc,
    node: gorca_model::DocNodeId,
    leaf: bool,
    meta: gorca_graph::GraphMeta,
) -> Option<super::vectors::RawFields> {
    super::vectors::raw_doc_node(snapshot, node, leaf, meta)
}

fn raw_mirror_for(
    handle: &gorca_mirror::MirrorHandle,
    node: gorca_model::NodeKey,
    leaf: bool,
) -> Option<super::vectors::RawFields> {
    super::vectors::raw_mirror_node(handle, node, leaf)
}

struct RelatedBuilder<'a> {
    session: &'a SessionKey,
    counters: &'a ReprCounters,
    store: FeatureStore,
    text_index: ExactF32,
    struct_index: ExactF32,
    text_keys: Vec<ContentKey>,
    struct_keys: Vec<ContentKey>,
    text_slots: BTreeMap<ContentKey, u32>,
    struct_slots: BTreeMap<ContentKey, u32>,
    nodes: Vec<RelatedNode>,
    partial: bool,
}

impl RelatedBuilder<'_> {
    fn add_node(
        &mut self,
        index: usize,
        features: &gorca_graph::NodeFeatures,
        raw: &super::vectors::RawFields,
        editable_ancestor: bool,
    ) -> bool {
        let hasher = HmacSha256;
        let policy = DefaultPrivacyPolicy;
        let candidate = super::vectors::candidate_view(features, Some(raw), editable_ancestor);
        let views = match encode_candidate(&hasher, self.session, &policy, &candidate) {
            CandidateOutcome::Encoded(views) => views,
            CandidateOutcome::Excluded(Exclusion::Unknown) => {
                self.counters.keys_blocked.fetch_add(1, Ordering::Relaxed);
                return true;
            }
            CandidateOutcome::Excluded(_) => return true,
            CandidateOutcome::EncodeFailed(_) => {
                self.counters
                    .encode_failures
                    .fetch_add(1, Ordering::Relaxed);
                self.counters.keys_blocked.fetch_add(1, Ordering::Relaxed);
                return true;
            }
        };
        let Ok(node_index) = u32::try_from(index) else {
            return false;
        };
        let Some(text_slot) = self.add_view(&views, true, node_index) else {
            self.partial = true;
            return false;
        };
        if let Some(node) = self.nodes.get_mut(index) {
            node.text = Some(text_slot);
        }
        let Some(struct_slot) = self.add_view(&views, false, node_index) else {
            self.partial = true;
            return false;
        };
        if let Some(node) = self.nodes.get_mut(index) {
            node.structure = Some(struct_slot);
        }
        true
    }

    fn add_view(&mut self, views: &EncodedViews, text: bool, node_index: u32) -> Option<u32> {
        let (view, keys, slots, exact) = if text {
            (
                &views.text,
                &mut self.text_keys,
                &mut self.text_slots,
                &mut self.text_index,
            )
        } else {
            (
                &views.structure,
                &mut self.struct_keys,
                &mut self.struct_slots,
                &mut self.struct_index,
            )
        };
        if let Some(&slot) = slots.get(&view.key) {
            if !self.store.add_posting(view.key, node_index) {
                return None;
            }
            return Some(slot);
        }
        if !self
            .store
            .insert(view.key, view.encoder, Arc::clone(&view.vector))
        {
            return None;
        }
        if !self.store.acquire(view.key, view.encoder) {
            return None;
        }
        if !self.store.add_posting(view.key, node_index) {
            return None;
        }
        let slot = u32::try_from(keys.len()).ok()?;
        keys.push(view.key);
        slots.insert(view.key, slot);
        exact.upsert_shared(ItemId(slot), Arc::clone(&view.vector));
        Some(slot)
    }
}

/// Rank a warm related index (worker entry point).
pub(crate) fn rank_index(index: &RelatedIndex, current: u32) -> RelatedRanking {
    index.rank(current)
}

/// Rank with cooperative cancellation for the worker query deadline.
pub(crate) fn rank_index_cancelled(
    index: &RelatedIndex,
    current: u32,
    cancel: &AtomicBool,
) -> Result<RelatedRanking, ReprError> {
    index.rank_cancelable(current, Some(cancel))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gorca_features::{EncoderId, EncoderKind};
    use gorca_model::DocId;
    use gorca_model::fact::ContentKey;
    use gorca_vector::{ExactF32, ItemId};

    use super::*;

    fn enc(dim: u16) -> EncoderId {
        EncoderId {
            kind: EncoderKind::HashNgram,
            version: 1,
            dim,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_view(
        store: &mut FeatureStore,
        keys: &mut Vec<ContentKey>,
        slots: &mut BTreeMap<ContentKey, u32>,
        exact: &mut ExactF32,
        key: ContentKey,
        vector: &[f32],
        encoder: EncoderId,
        node_index: u32,
    ) -> u32 {
        if let Some(&slot) = slots.get(&key) {
            assert!(store.add_posting(key, node_index));
            return slot;
        }
        let arc: Arc<[f32]> = Arc::from(vector);
        assert!(store.insert(key, encoder, Arc::clone(&arc)));
        assert!(store.acquire(key, encoder));
        assert!(store.add_posting(key, node_index));
        let slot = u32::try_from(keys.len()).expect("slot");
        keys.push(key);
        slots.insert(key, slot);
        exact.upsert_shared(ItemId(slot), arc);
        slot
    }

    struct Builder {
        store: FeatureStore,
        text_index: ExactF32,
        struct_index: ExactF32,
        text_keys: Vec<ContentKey>,
        struct_keys: Vec<ContentKey>,
        text_slots: BTreeMap<ContentKey, u32>,
        struct_slots: BTreeMap<ContentKey, u32>,
        nodes: Vec<RelatedNode>,
        targets: Vec<ScopeNodeRef>,
    }

    impl Builder {
        fn new() -> Self {
            Self {
                store: FeatureStore::new(1 << 20),
                text_index: ExactF32::new(4),
                struct_index: ExactF32::new(2),
                text_keys: Vec::new(),
                struct_keys: Vec::new(),
                text_slots: BTreeMap::new(),
                struct_slots: BTreeMap::new(),
                nodes: Vec::new(),
                targets: Vec::new(),
            }
        }

        fn add(
            &mut self,
            text: Option<(u128, [f32; 4])>,
            structure: Option<(u128, [f32; 2])>,
        ) -> usize {
            let node = self.nodes.len();
            let node_u32 = u32::try_from(node).expect("node index");
            let mut entry = RelatedNode::default();
            if let Some((key, vector)) = text {
                entry.text = Some(add_view(
                    &mut self.store,
                    &mut self.text_keys,
                    &mut self.text_slots,
                    &mut self.text_index,
                    ContentKey(key),
                    &vector,
                    enc(4),
                    node_u32,
                ));
            }
            if let Some((key, vector)) = structure {
                entry.structure = Some(add_view(
                    &mut self.store,
                    &mut self.struct_keys,
                    &mut self.struct_slots,
                    &mut self.struct_index,
                    ContentKey(key),
                    &vector,
                    enc(2),
                    node_u32,
                ));
            }
            self.nodes.push(entry);
            self.targets.push(ScopeNodeRef {
                scope: GraphScope::Document(DocId(1)),
                node: ReviewNode::Desktop,
            });
            node
        }

        fn build(self, proximity: Vec<Vec<(u32, u16)>>, partial: bool) -> RelatedIndex {
            RelatedIndex {
                key: RelatedKey {
                    scope: GraphScope::Document(DocId(1)),
                    revision: 1,
                    epoch: Epoch(1),
                    avail_mask: 0,
                    availability: [0; 3],
                    context: [0; 3],
                    params_version: gorca_represent::FIELD_VERSION,
                },
                targets: self.targets.into(),
                nodes: self.nodes.into(),
                text_keys: self.text_keys.into(),
                struct_keys: self.struct_keys.into(),
                text_index: self.text_index,
                struct_index: self.struct_index,
                store: self.store,
                proximity: proximity.into(),
                partial,
                accounted_bytes: 0,
            }
        }
    }

    #[test]
    fn rank_fuses_text_structure_proximity_by_weighted_rrf_in_fixed_order() {
        let mut b = Builder::new();
        // node 0: query text [1,0,0,0], struct [1,0]
        let _q = b.add(Some((1, [1.0, 0.0, 0.0, 0.0])), Some((10, [1.0, 0.0])));
        // node 1: cos .8 text, cos 1 struct; 2-hop proximity psi 80 through node 2
        let _n1 = b.add(Some((2, [0.8, 0.6, 0.0, 0.0])), Some((11, [1.0, 0.0])));
        // node 2: cos .6 text, cos .8 struct; 1-hop proximity psi 100
        let _n2 = b.add(Some((3, [0.6, 0.8, 0.0, 0.0])), Some((12, [0.8, 0.6])));
        // node 3: zero text/struct; 2-hop proximity psi 40 through node 2
        let _n3 = b.add(Some((4, [0.0, 1.0, 0.0, 0.0])), Some((13, [0.0, 1.0])));
        let proximity = vec![
            vec![(2, 100)],
            vec![],
            vec![(0, 100), (1, 80), (3, 40)],
            vec![],
        ];
        let index = b.build(proximity, false);
        let ranking = index.rank(0);
        assert!(!ranking.absent);
        assert!(!ranking.partial);
        assert_eq!(ranking.indices, vec![1, 2, 3]);
        // Expected weighted RRF numerators in f64 (weights 1.0, 0.5, 0.25; K = 60):
        let expected = [
            1.0 / 61.0 + 0.5 / 61.0 + 0.25 / 62.0,
            1.0 / 62.0 + 0.5 / 62.0 + 0.25 / 61.0,
        ];
        assert!(expected[0] > expected[1]);
    }

    #[test]
    fn rank_expands_duplicate_postings_and_excludes_every_query_key_duplicate() {
        let mut b = Builder::new();
        let q = b.add(Some((1, [1.0, 0.0, 0.0, 0.0])), Some((10, [1.0, 0.0])));
        let n1 = b.add(Some((2, [0.8, 0.6, 0.0, 0.0])), Some((11, [1.0, 0.0])));
        // Same text key as n1: duplicate posting expanded after unique-key ranking.
        let n2 = b.add(Some((2, [0.8, 0.6, 0.0, 0.0])), Some((12, [0.8, 0.6])));
        // Same text key as the query: excluded entirely.
        let dup_q = b.add(Some((1, [1.0, 0.0, 0.0, 0.0])), Some((13, [0.0, 1.0])));
        // No text vector: not a candidate (filter before ranking).
        let empty = b.add(None, Some((14, [1.0, 0.0])));
        let index = b.build(vec![Vec::new(); 5], false);
        let ranking = index.rank(u32::try_from(q).expect("q"));
        assert!(!ranking.absent);
        assert!(!ranking.indices.contains(&u32::try_from(q).expect("q")));
        assert!(
            !ranking
                .indices
                .contains(&u32::try_from(dup_q).expect("dup"))
        );
        assert!(
            !ranking
                .indices
                .contains(&u32::try_from(empty).expect("empty"))
        );
        assert!(ranking.indices.contains(&u32::try_from(n1).expect("n1")));
        assert!(ranking.indices.contains(&u32::try_from(n2).expect("n2")));
        assert_eq!(ranking.indices.len(), 2);
        assert!(index.rank(u32::try_from(empty).expect("empty")).absent);
        assert!(index.rank(99).absent);
    }

    #[test]
    fn rank_reports_partial_and_absent_and_never_exposes_keys_or_text() {
        let mut b = Builder::new();
        let q = b.add(Some((1, [1.0, 0.0, 0.0, 0.0])), Some((10, [1.0, 0.0])));
        let _n1 = b.add(Some((2, [0.8, 0.6, 0.0, 0.0])), Some((11, [1.0, 0.0])));
        let index = b.build(vec![Vec::new(); 2], true);
        let ranking = index.rank(u32::try_from(q).expect("q"));
        assert!(ranking.partial);
        assert!(!ranking.absent);
        let debug = format!("{index:?}");
        assert!(!debug.contains("ContentKey"));
        assert!(debug.contains("partial: true"));
    }
}
