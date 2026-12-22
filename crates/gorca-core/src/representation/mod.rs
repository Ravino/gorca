// SPDX-License-Identifier: GPL-3.0-or-later
//! Core representation worker, cache and scope model (ADR-0036 §5.2, §5.3).
//!
//! The Reader never builds a presentation field. Explicit preview commands hand a cheap live
//! source (`DocRead` / `MirrorHandle` clones or a fixture) to a single worker task; the worker
//! builds the GV snapshot with aligned ids and the pure field, under a deadline and a
//! cooperative cancellation flag. The Reader only reads immutable [`ScopeField`] snapshots from
//! a bounded 32 MiB LRU cache.

mod commands;
mod related;
#[cfg(test)]
mod related_tests;
#[cfg(test)]
mod tests;
mod vectors;
mod worker;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_config::ExperimentalSettings;
use gorca_doc::web::DocRead;
use gorca_features::{DEFAULT_STORE_BUDGET, SessionKey};
use gorca_graph::{GraphKeys, GraphMeta, GraphScope, GraphSnapshot};
use gorca_mirror::MirrorHandle;
use gorca_model::{DocId, Epoch, NodeKey};
use gorca_represent::tables::FieldParams;
use gorca_represent::units::{Availability, Context, Milli, active_mask};
use gorca_represent::{FieldSnapshot, NodeIdentity};
use gorca_rt::mpsc;

use crate::review::cursor::ReviewNode;
use crate::review::jump::JumpTarget;

pub use commands::{CoverageReport, coverage_alternative_report};
pub use related::{
    RELATED_BUILD_DEADLINE, RELATED_QUERY_DEADLINE, RelatedIndex, RelatedKey, RelatedNode,
    RelatedRanking,
};
pub use worker::{run_worker, run_worker_job, run_worker_supervised};

/// Field cache budget (ADR-0036 §5.3): 32 MiB.
pub const FIELD_CACHE_BUDGET: usize = 32 * 1024 * 1024;
/// Interactive deadline of one field build (ADR-0036 §5.3).
pub const FIELD_DEADLINE: Duration = Duration::from_millis(250);
/// Bounded request queue between the Reader and the single worker.
pub const REPR_REQUEST_QUEUE: usize = 16;
/// Related-store budget across cached scopes (ADR-0036 §3.8): 96 MiB.
pub const RELATED_CACHE_BUDGET: usize = DEFAULT_STORE_BUDGET;
/// Reader-side grace after an absolute request deadline before a stuck build/query is turned
/// into a typed timeout failure (ADR-0036 §5.3 R-7: deadline + 5 ms).
pub(crate) const READER_DEADLINE_GRACE: Duration = Duration::from_millis(5);
/// The availability context in 0.6.0: gorca does not sense context (`k = 1000`).
pub const DEFAULT_CONTEXT: Context = [Milli::ONE, Milli::ONE, Milli::ONE];

/// One live target of a field node: the scope to validate and the review node to jump to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ScopeNodeRef {
    pub scope: GraphScope,
    pub node: ReviewNode,
}

impl ScopeNodeRef {
    pub const fn jump_target(self) -> JumpTarget {
        JumpTarget {
            scope: self.scope,
            node: self.node,
            offset: None,
        }
    }
}

/// Cheap live source for one field build (ADR-0036 §5.2). Clones never build or hold an owned
/// document snapshot; the worker reads the current `DocRead`/`MirrorHandle` when it runs.
#[derive(Clone)]
pub enum ScopeSource {
    Document(DocId, DocRead, GraphMeta),
    Surface(NodeKey, MirrorHandle),
    Desktop(Vec<(NodeKey, MirrorHandle)>),
    Fixture(GraphSnapshot, Vec<ScopeNodeRef>),
}

impl std::fmt::Debug for ScopeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Document(doc, _, _) => f.debug_tuple("Document").field(doc).finish(),
            Self::Surface(surface, _) => f.debug_tuple("Surface").field(surface).finish(),
            Self::Desktop(parts) => f.debug_tuple("Desktop").field(&parts.len()).finish(),
            Self::Fixture(snapshot, refs) => f
                .debug_tuple("fixture")
                .field(&snapshot.scope)
                .field(&refs.len())
                .finish(),
        }
    }
}

impl ScopeSource {
    /// Scope of the field this source builds.
    pub fn scope(&self) -> GraphScope {
        match self {
            Self::Document(doc, _, _) => GraphScope::Document(*doc),
            Self::Surface(surface, _) => GraphScope::Surface(*surface),
            Self::Desktop(_) => GraphScope::Desktop,
            Self::Fixture(snapshot, _) => snapshot.scope,
        }
    }

    /// Cheap revision read of the live source, O(1) and never builds a graph.
    pub fn revision(&self) -> u64 {
        match self {
            Self::Document(_, read, _) => read.with(gorca_doc::web::WebDoc::revision),
            Self::Surface(_, handle) => gorca_mirror::MirrorRead::revision(handle),
            Self::Desktop(parts) => parts
                .iter()
                .map(|(_, handle)| gorca_mirror::MirrorRead::revision(handle))
                .max()
                .unwrap_or(0),
            Self::Fixture(snapshot, _) => snapshot.revision,
        }
    }

    /// Cheap scope revision used by the cache key for the desktop's current surfaces.
    pub fn revision_for(&self, scope: GraphScope) -> u64 {
        if scope == self.scope() {
            self.revision()
        } else {
            0
        }
    }
}

/// Cache key of one immutable field snapshot (ADR-0036 §5.2): scope, live revision, privacy /
/// masking epoch, active availability mask and the exact per-mille vectors and table version.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct FieldKey {
    pub scope: GraphScope,
    pub revision: u64,
    pub epoch: Epoch,
    pub avail_mask: u8,
    pub availability: [u16; 3],
    pub context: [u16; 3],
    pub params_version: &'static str,
}

impl FieldKey {
    #[must_use]
    pub fn new(
        scope: GraphScope,
        revision: u64,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        _params: &FieldParams,
    ) -> FieldKey {
        let avail = [
            availability[0].clamped_value(),
            availability[1].clamped_value(),
            availability[2].clamped_value(),
        ];
        let ctx = [
            context[0].clamped_value(),
            context[1].clamped_value(),
            context[2].clamped_value(),
        ];
        FieldKey {
            scope,
            revision,
            epoch,
            avail_mask: active_mask(availability).bits(),
            availability: avail,
            context: ctx,
            params_version: gorca_represent::FIELD_VERSION,
        }
    }
}

/// What one worker job does (ADR-0036 §5.2).
#[derive(Clone, Debug)]
pub enum ReprRequestKind {
    /// Build the presentation field for the scope.
    Field,
    /// Build the related index for the scope and optionally rank `current`.
    RelatedBuild { current: Option<ReviewNode> },
    /// Rank one block against an already built warm related index.
    RelatedQuery {
        index: Arc<RelatedIndex>,
        current: u32,
    },
}

/// One worker request (bounded channel).
#[derive(Clone, Debug)]
pub struct ReprRequest {
    pub job: u64,
    pub key: FieldKey,
    pub source: ScopeSource,
    pub kind: ReprRequestKind,
    /// Absolute instant computed when the request is enqueued (ADR-0036 §5.3); queueing
    /// behind earlier work never extends it.
    pub deadline: Instant,
}

/// One worker reply (returned to the Reader on the background lane).
#[derive(Clone, Debug)]
pub enum ReprReply {
    Built {
        job: u64,
        key: FieldKey,
        field: Arc<ScopeField>,
    },
    Failed {
        job: u64,
        key: FieldKey,
        err: ReprError,
    },
    RelatedBuilt {
        job: u64,
        key: FieldKey,
        index: Arc<RelatedIndex>,
        query: Option<(u32, RelatedRanking)>,
    },
    RelatedQueried {
        job: u64,
        key: FieldKey,
        node: u32,
        ranking: RelatedRanking,
    },
    RelatedBuildFailed {
        job: u64,
        key: FieldKey,
        err: ReprError,
    },
    RelatedQueryFailed {
        job: u64,
        key: FieldKey,
        node: u32,
        err: ReprError,
    },
}

impl ReprReply {
    pub fn key(&self) -> FieldKey {
        match self {
            Self::Built { key, .. }
            | Self::Failed { key, .. }
            | Self::RelatedBuilt { key, .. }
            | Self::RelatedQueried { key, .. }
            | Self::RelatedBuildFailed { key, .. }
            | Self::RelatedQueryFailed { key, .. } => *key,
        }
    }
    pub fn job(&self) -> u64 {
        match self {
            Self::Built { job, .. }
            | Self::Failed { job, .. }
            | Self::RelatedBuilt { job, .. }
            | Self::RelatedQueried { job, .. }
            | Self::RelatedBuildFailed { job, .. }
            | Self::RelatedQueryFailed { job, .. } => *job,
        }
    }
    pub fn is_related(&self) -> bool {
        matches!(
            self,
            Self::RelatedBuilt { .. }
                | Self::RelatedQueried { .. }
                | Self::RelatedBuildFailed { .. }
                | Self::RelatedQueryFailed { .. }
        )
    }
}

/// Cache state of one scope's related index (ADR-0036 §5.2).
#[derive(Clone, Debug)]
pub enum RelatedState {
    Off,
    Absent,
    Building {
        job: u64,
        deadline: Instant,
        /// Conservative budget reservation while the worker may hold a new store, so a rebuild
        /// cannot peak above the 96 MiB cache budget beside a warm ready index.
        reserved_bytes: usize,
    },
    Ready {
        rev: u64,
        index: Arc<RelatedIndex>,
    },
    Failed {
        rev: u64,
        err: ReprError,
    },
}

/// Result of a warm/cold related index lookup.
#[derive(Clone, Debug)]
pub enum RelatedLookup {
    Ready(Arc<RelatedIndex>),
    Pending,
    Failed(ReprError),
    Missing,
    Disabled,
}

/// Result of a warm/cold related query lookup.
#[derive(Clone, Debug)]
pub enum RelatedQueryLookup {
    Ready(Arc<RelatedRanking>),
    Pending,
    Failed(ReprError),
    Missing,
    Disabled,
}

/// Failure kinds of a field build (ADR-0036 §5.2, §5.5).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, thiserror::Error)]
pub enum ReprError {
    #[error("field build deadline exceeded")]
    Timeout,
    #[error("field build cancelled")]
    Canceled,
    #[error("stale field reply")]
    Stale,
    #[error("field scope unavailable")]
    Unavailable,
    #[error("field build failed")]
    Internal,
}

/// Cache state of one scope (ADR-0036 §5.2).
#[derive(Clone, Debug)]
pub enum FieldState {
    Off,
    Empty,
    Building {
        job: u64,
        deadline: Instant,
    },
    Ready {
        key: FieldKey,
        field: Arc<ScopeField>,
    },
    Failed {
        key: FieldKey,
        err: ReprError,
    },
}

/// Immutable derived field plus the live-only target table aligned with its nodes.
#[derive(Debug)]
pub struct ScopeField {
    pub key: FieldKey,
    pub snapshot: Arc<FieldSnapshot>,
    pub targets: Arc<[ScopeNodeRef]>,
    pub rev: u64,
    pub epoch: Epoch,
}

impl ScopeField {
    /// Approximate heap cost of the field and its side table (counted against the 32 MiB cap).
    pub fn estimated_bytes(&self) -> usize {
        let nodes = self.snapshot.node_count();
        let edges = self.snapshot.edge_count();
        nodes
            .saturating_mul(44)
            .saturating_add(edges.saturating_mul(17))
            .saturating_add(self.targets.len().saturating_mul(16))
    }

    pub fn identity(&self, index: u32) -> Option<NodeIdentity> {
        self.snapshot
            .identities
            .get(usize::try_from(index).ok()?)
            .copied()
    }

    pub fn target(&self, index: u32) -> Option<ScopeNodeRef> {
        self.targets.get(usize::try_from(index).ok()?).copied()
    }

    /// Index of a live review target in this field, if present.
    pub fn index_of(&self, node: ReviewNode) -> Option<u32> {
        self.targets
            .iter()
            .position(|t| t.node == node)
            .and_then(|i| u32::try_from(i).ok())
    }
}

/// Result of a warm cache lookup before any request is made.
#[derive(Clone, Debug)]
pub enum CacheLookup {
    Ready(Arc<ScopeField>),
    Pending,
    Failed(ReprError),
    Missing,
    Disabled,
}

struct CacheEntry {
    key: FieldKey,
    state: FieldState,
    bytes: usize,
    tick: u64,
}

#[derive(Default)]
struct FieldCache {
    entries: HashMap<GraphScope, CacheEntry>,
    bytes: usize,
    tick: u64,
}

impl FieldCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    fn tick_after(&mut self, tick: u64) -> u64 {
        self.tick = self.tick.max(tick).saturating_add(1);
        self.tick
    }

    fn expire_building(entry: &mut CacheEntry, key: &FieldKey, now: Instant) -> bool {
        let FieldState::Building { deadline, .. } = entry.state else {
            return false;
        };
        if now >= deadline + READER_DEADLINE_GRACE {
            entry.bytes = 0;
            entry.state = FieldState::Failed {
                key: *key,
                err: ReprError::Timeout,
            };
            true
        } else {
            false
        }
    }

    fn peek(&mut self, key: &FieldKey, now: Instant) -> (CacheLookup, bool) {
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (CacheLookup::Missing, false);
        };
        if entry.key != *key {
            return (CacheLookup::Missing, false);
        }
        if Self::expire_building(entry, key, now) {
            return (CacheLookup::Failed(ReprError::Timeout), true);
        }
        match &entry.state {
            FieldState::Off | FieldState::Empty => (CacheLookup::Missing, false),
            FieldState::Building { .. } => (CacheLookup::Pending, false),
            FieldState::Ready { field, .. } => (CacheLookup::Ready(Arc::clone(field)), false),
            FieldState::Failed { err, .. } => (CacheLookup::Failed(*err), false),
        }
    }

    fn lookup(&mut self, key: &FieldKey, now: Instant) -> (CacheLookup, bool) {
        let tick = self.next_tick();
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (CacheLookup::Missing, false);
        };
        if entry.key != *key {
            return (CacheLookup::Missing, false);
        }
        if Self::expire_building(entry, key, now) {
            return (CacheLookup::Failed(ReprError::Timeout), true);
        }
        match &entry.state {
            FieldState::Off | FieldState::Empty => (CacheLookup::Missing, false),
            FieldState::Building { .. } => (CacheLookup::Pending, false),
            FieldState::Ready { field, .. } => {
                entry.tick = tick;
                (CacheLookup::Ready(Arc::clone(field)), false)
            }
            FieldState::Failed { err, .. } => (CacheLookup::Failed(*err), false),
        }
    }

    fn expire_due(&mut self, now: Instant) -> usize {
        let mut expired = 0usize;
        for entry in self.entries.values_mut() {
            let key = entry.key;
            if Self::expire_building(entry, &key, now) {
                expired = expired.saturating_add(1);
            }
        }
        if expired > 0 {
            self.bytes = Self::recompute_bytes(&self.entries);
        }
        expired
    }

    fn fail_building(&mut self, err: ReprError) -> usize {
        let mut failed = 0usize;
        for entry in self.entries.values_mut() {
            let key = entry.key;
            if let FieldState::Building { .. } = entry.state {
                entry.state = FieldState::Failed { key, err };
                entry.bytes = 0;
                failed = failed.saturating_add(1);
            }
        }
        failed
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|e| match e.state {
                FieldState::Building { deadline, .. } => Some(deadline),
                FieldState::Off
                | FieldState::Empty
                | FieldState::Ready { .. }
                | FieldState::Failed { .. } => None,
            })
            .min()
    }

    fn finish(&mut self, reply: &ReprReply) -> (bool, bool) {
        let key = reply.key();
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (false, true);
        };
        if entry.key != key {
            return (false, true);
        }
        let FieldState::Building { job, .. } = entry.state else {
            return (false, true);
        };
        if job != reply.job() {
            return (false, true);
        }
        let old_tick = entry.tick;
        let built = match reply {
            ReprReply::Built { field, .. } => Some(field.estimated_bytes()),
            ReprReply::Failed { .. } => None,
            ReprReply::RelatedBuilt { .. }
            | ReprReply::RelatedQueried { .. }
            | ReprReply::RelatedBuildFailed { .. }
            | ReprReply::RelatedQueryFailed { .. } => return (false, true),
        };
        let bytes = built.unwrap_or(0);
        match reply {
            ReprReply::Built { field, .. } => {
                entry.bytes = bytes;
                entry.state = FieldState::Ready {
                    key,
                    field: Arc::clone(field),
                };
            }
            ReprReply::Failed { err, .. } => {
                entry.bytes = 0;
                entry.state = FieldState::Failed { key, err: *err };
            }
            ReprReply::RelatedBuilt { .. }
            | ReprReply::RelatedQueried { .. }
            | ReprReply::RelatedBuildFailed { .. }
            | ReprReply::RelatedQueryFailed { .. } => {}
        }
        entry.tick = old_tick;
        let tick = self.tick_after(old_tick);
        if let Some(e) = self.entries.get_mut(&key.scope) {
            e.tick = tick;
        }
        (true, false)
    }

    fn recompute_bytes(entries: &HashMap<GraphScope, CacheEntry>) -> usize {
        entries
            .values()
            .map(|e| match &e.state {
                FieldState::Ready { field, .. } => field.estimated_bytes(),
                FieldState::Off
                | FieldState::Empty
                | FieldState::Building { .. }
                | FieldState::Failed { .. } => 0,
            })
            .fold(0usize, usize::saturating_add)
    }

    fn evict_to_budget(&mut self, budget: usize) -> usize {
        let mut evicted = 0usize;
        while self.bytes > budget {
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| matches!(e.state, FieldState::Ready { .. }))
                .min_by_key(|(_, e)| e.tick)
                .map(|(scope, _)| *scope);
            let Some(scope) = victim else {
                break;
            };
            if let Some(old) = self.entries.remove(&scope)
                && let FieldState::Ready { field, .. } = old.state
            {
                self.bytes = self.bytes.saturating_sub(field.estimated_bytes());
                evicted = evicted.saturating_add(1);
            }
        }
        self.bytes = Self::recompute_bytes(&self.entries);
        evicted
    }
}

/// Counters exposed to `gorca ctl status` / `counters.toml [extra]`: counts and bytes only,
/// never content, keys or vectors (ADR-0036 §4.4).
#[derive(Debug, Default)]
pub struct ReprCounters {
    pub field_builds: AtomicU64,
    pub field_hits: AtomicU64,
    pub field_misses: AtomicU64,
    pub field_failures: AtomicU64,
    pub field_stale_drops: AtomicU64,
    pub field_nodes: AtomicU64,
    pub field_edges: AtomicU64,
    pub field_bytes: AtomicU64,
    pub field_ms_p99: AtomicU64,
    pub field_evictions: AtomicU64,
    pub safe_off: AtomicU64,
    /// Reserved 0.6c counters (always zero in 0.6b).
    pub related_builds: AtomicU64,
    pub related_queries: AtomicU64,
    pub related_failures: AtomicU64,
    pub vector_entries: AtomicU64,
    pub vector_bytes: AtomicU64,
    pub encode_failures: AtomicU64,
    pub keys_blocked: AtomicU64,
    pub revocations: AtomicU64,
}

/// Snapshot of [`ReprCounters`] for diagnostics/status.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ReprCountersSnapshot {
    pub field_builds: u64,
    pub field_hits: u64,
    pub field_misses: u64,
    pub field_failures: u64,
    pub field_stale_drops: u64,
    pub field_nodes: u64,
    pub field_edges: u64,
    pub field_bytes: u64,
    pub field_ms_p99: u64,
    pub field_evictions: u64,
    pub safe_off: u64,
    pub related_builds: u64,
    pub related_queries: u64,
    pub related_failures: u64,
    pub vector_entries: u64,
    pub vector_bytes: u64,
    pub encode_failures: u64,
    pub keys_blocked: u64,
    pub revocations: u64,
}

impl ReprCounters {
    pub fn snapshot(&self) -> ReprCountersSnapshot {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        ReprCountersSnapshot {
            field_builds: g(&self.field_builds),
            field_hits: g(&self.field_hits),
            field_misses: g(&self.field_misses),
            field_failures: g(&self.field_failures),
            field_stale_drops: g(&self.field_stale_drops),
            field_nodes: g(&self.field_nodes),
            field_edges: g(&self.field_edges),
            field_bytes: g(&self.field_bytes),
            field_ms_p99: g(&self.field_ms_p99),
            field_evictions: g(&self.field_evictions),
            safe_off: g(&self.safe_off),
            related_builds: g(&self.related_builds),
            related_queries: g(&self.related_queries),
            related_failures: g(&self.related_failures),
            vector_entries: g(&self.vector_entries),
            vector_bytes: g(&self.vector_bytes),
            encode_failures: g(&self.encode_failures),
            keys_blocked: g(&self.keys_blocked),
            revocations: g(&self.revocations),
        }
    }
}

#[derive(Clone, Debug)]
enum QueryState {
    Pending { job: u64, deadline: Instant },
    Ready(Arc<RelatedRanking>),
    Failed(ReprError),
}

#[derive(Clone, Debug)]
struct QueryCache {
    node: u32,
    state: QueryState,
}

#[derive(Clone, Debug)]
struct RelatedEntry {
    key: RelatedKey,
    field_key: FieldKey,
    state: RelatedState,
    tick: u64,
    query: Option<QueryCache>,
}

#[derive(Default)]
struct RelatedCache {
    entries: HashMap<GraphScope, RelatedEntry>,
    bytes: usize,
    tick: u64,
}

impl RelatedCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    fn expire_building(entry: &mut RelatedEntry, now: Instant) -> bool {
        let RelatedState::Building { deadline, .. } = entry.state else {
            return false;
        };
        if now >= deadline + READER_DEADLINE_GRACE {
            let rev = entry.field_key.revision;
            entry.state = RelatedState::Failed {
                rev,
                err: ReprError::Timeout,
            };
            entry.query = None;
            true
        } else {
            false
        }
    }

    fn expire_query(entry: &mut RelatedEntry, node: u32, now: Instant) -> bool {
        let Some(query) = entry.query.as_mut() else {
            return false;
        };
        if query.node != node {
            return false;
        }
        let QueryState::Pending { deadline, .. } = query.state else {
            return false;
        };
        if now >= deadline + READER_DEADLINE_GRACE {
            query.state = QueryState::Failed(ReprError::Timeout);
            true
        } else {
            false
        }
    }

    fn peek(&mut self, key: &RelatedKey, now: Instant) -> (RelatedLookup, bool) {
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (RelatedLookup::Missing, false);
        };
        if entry.key != *key {
            return (RelatedLookup::Missing, false);
        }
        if Self::expire_building(entry, now) {
            self.bytes = Self::recompute_bytes(&self.entries);
            return (RelatedLookup::Failed(ReprError::Timeout), true);
        }
        match &entry.state {
            RelatedState::Off | RelatedState::Absent => (RelatedLookup::Missing, false),
            RelatedState::Building { .. } => (RelatedLookup::Pending, false),
            RelatedState::Ready { index, .. } => (RelatedLookup::Ready(Arc::clone(index)), false),
            RelatedState::Failed { err, .. } => (RelatedLookup::Failed(*err), false),
        }
    }

    fn lookup(&mut self, key: &RelatedKey, now: Instant) -> (RelatedLookup, bool) {
        let tick = self.next_tick();
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (RelatedLookup::Missing, false);
        };
        if entry.key != *key {
            return (RelatedLookup::Missing, false);
        }
        if Self::expire_building(entry, now) {
            self.bytes = Self::recompute_bytes(&self.entries);
            return (RelatedLookup::Failed(ReprError::Timeout), true);
        }
        match &entry.state {
            RelatedState::Off | RelatedState::Absent => (RelatedLookup::Missing, false),
            RelatedState::Building { .. } => (RelatedLookup::Pending, false),
            RelatedState::Ready { index, .. } => {
                entry.tick = tick;
                (RelatedLookup::Ready(Arc::clone(index)), false)
            }
            RelatedState::Failed { err, .. } => (RelatedLookup::Failed(*err), false),
        }
    }

    fn expire_due(&mut self, now: Instant) -> usize {
        let mut expired = 0usize;
        for entry in self.entries.values_mut() {
            if Self::expire_building(entry, now) {
                expired = expired.saturating_add(1);
            }
            if let Some(query) = entry.query.as_mut() {
                let node = query.node;
                if Self::expire_query(entry, node, now) {
                    expired = expired.saturating_add(1);
                }
            }
        }
        if expired > 0 {
            self.bytes = Self::recompute_bytes(&self.entries);
        }
        expired
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut best: Option<Instant> = None;
        let mut consider = |d: Instant| {
            best = Some(best.map_or(d, |b| b.min(d)));
        };
        for entry in self.entries.values() {
            if let RelatedState::Building { deadline, .. } = entry.state {
                consider(deadline);
            }
            if let Some(query) = entry.query.as_ref()
                && let QueryState::Pending { deadline, .. } = query.state
            {
                consider(deadline);
            }
        }
        best
    }

    fn recompute_bytes(entries: &HashMap<GraphScope, RelatedEntry>) -> usize {
        entries
            .values()
            .map(|e| match &e.state {
                RelatedState::Ready { index, .. } => index.bytes(),
                RelatedState::Building { reserved_bytes, .. } => *reserved_bytes,
                RelatedState::Off | RelatedState::Absent | RelatedState::Failed { .. } => 0,
            })
            .fold(0usize, usize::saturating_add)
    }

    fn evict_to_budget(&mut self, budget: usize, keep: Option<GraphScope>) -> usize {
        let mut evicted = 0usize;
        while self.bytes > budget {
            let victim = self
                .entries
                .iter()
                .filter(|(scope, e)| {
                    matches!(e.state, RelatedState::Ready { .. }) && Some(**scope) != keep
                })
                .min_by_key(|(_, e)| e.tick)
                .map(|(scope, _)| *scope);
            let Some(scope) = victim else {
                break;
            };
            if let Some(old) = self.entries.remove(&scope)
                && let RelatedState::Ready { index, .. } = old.state
            {
                self.bytes = self.bytes.saturating_sub(index.bytes());
                evicted = evicted.saturating_add(1);
            }
        }
        self.bytes = Self::recompute_bytes(&self.entries);
        evicted
    }

    fn remove_scope(&mut self, scope: GraphScope) -> Option<RelatedEntry> {
        let removed = self.entries.remove(&scope);
        if removed.is_some() {
            self.bytes = Self::recompute_bytes(&self.entries);
        }
        removed
    }

    fn clear(&mut self) -> usize {
        let dropped = self.entries.len();
        self.entries.clear();
        self.bytes = 0;
        self.tick = 0;
        dropped
    }

    fn fail_in_flight(&mut self, err: ReprError) -> usize {
        let mut failed = 0usize;
        for entry in self.entries.values_mut() {
            if let RelatedState::Building { .. } = entry.state {
                entry.state = RelatedState::Failed {
                    rev: entry.field_key.revision,
                    err,
                };
                entry.query = None;
                failed = failed.saturating_add(1);
            } else if let Some(query) = entry.query.as_mut()
                && let QueryState::Pending { .. } = query.state
            {
                query.state = QueryState::Failed(err);
                failed = failed.saturating_add(1);
            }
        }
        failed
    }
}

struct ReprShared {
    enabled: bool,
    epoch: AtomicU64,
    related: bool,
    summaries: bool,
    cache: Mutex<FieldCache>,
    related_cache: Mutex<RelatedCache>,
    related_store_budget: AtomicUsize,
    session_key: Option<Arc<SessionKey>>,
    tx: Mutex<Option<mpsc::Sender<ReprRequest>>>,
    counters: ReprCounters,
    next_job: AtomicU64,
    params: FieldParams,
    keys: GraphKeys,
    deadline: Duration,
    in_flight: AtomicUsize,
    /// Test-only fault injection for the supervised worker (0 none, 1 panic, 2 stall).
    #[cfg(test)]
    worker_fault: std::sync::atomic::AtomicU8,
}

/// Cloneable handle shared by the Reader, the chooser sources and the worker.
#[derive(Clone)]
pub struct RepresentationRuntime {
    shared: Arc<ReprShared>,
}

impl std::fmt::Debug for RepresentationRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepresentationRuntime")
            .field("enabled", &self.shared.enabled)
            .field("related", &self.shared.related)
            .field("summaries", &self.shared.summaries)
            .finish_non_exhaustive()
    }
}

impl Default for RepresentationRuntime {
    fn default() -> Self {
        Self::off()
    }
}

impl RepresentationRuntime {
    /// Preview entirely off: no worker, no channel, no cache entries, no grabbed keys.
    pub fn off() -> Self {
        Self {
            shared: Arc::new(ReprShared {
                enabled: false,
                epoch: AtomicU64::new(1),
                related: false,
                summaries: false,
                cache: Mutex::new(FieldCache::default()),
                related_cache: Mutex::new(RelatedCache::default()),
                related_store_budget: AtomicUsize::new(DEFAULT_STORE_BUDGET),
                session_key: None,
                tx: Mutex::new(None),
                counters: ReprCounters::default(),
                next_job: AtomicU64::new(1),
                params: FieldParams::v1(),
                keys: GraphKeys::process_keys(),
                deadline: FIELD_DEADLINE,
                in_flight: AtomicUsize::new(0),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
            }),
        }
    }

    /// Effective runtime from startup settings. The worker channel exists only when
    /// `experimental.representation` is effective true; `related` is active when both it and
    /// representation are on, while `summaries` stays reserved.
    pub fn from_experimental(
        settings: &ExperimentalSettings,
        keys: GraphKeys,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        if !settings.representation {
            return (Self::off(), None);
        }
        Self::enabled(
            settings.related_effective(),
            settings.summaries_effective(),
            keys,
            FIELD_DEADLINE,
        )
    }

    /// Enabled runtime with a bounded worker channel (tests and the daemon).
    pub fn enabled(
        related: bool,
        summaries: bool,
        keys: GraphKeys,
        deadline: Duration,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        let session = related.then(SessionKey::generate);
        Self::enabled_inner(related, summaries, keys, deadline, session)
    }

    fn enabled_inner(
        related: bool,
        summaries: bool,
        keys: GraphKeys,
        deadline: Duration,
        session: Option<SessionKey>,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        let (tx, rx) = mpsc::channel(REPR_REQUEST_QUEUE);
        let session_key = if related { session.map(Arc::new) } else { None };
        let rt = Self {
            shared: Arc::new(ReprShared {
                enabled: true,
                epoch: AtomicU64::new(1),
                related,
                summaries,
                cache: Mutex::new(FieldCache::default()),
                related_cache: Mutex::new(RelatedCache::default()),
                related_store_budget: AtomicUsize::new(DEFAULT_STORE_BUDGET),
                session_key,
                tx: Mutex::new(Some(tx)),
                counters: ReprCounters::default(),
                next_job: AtomicU64::new(1),
                params: FieldParams::v1(),
                keys,
                deadline,
                in_flight: AtomicUsize::new(0),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
            }),
        };
        (rt, Some(rx))
    }

    /// Enabled runtime with an explicit session key (deterministic tests/goldens).
    #[doc(hidden)]
    pub fn enabled_with_session(
        related: bool,
        summaries: bool,
        keys: GraphKeys,
        deadline: Duration,
        session: SessionKey,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        Self::enabled_inner(related, summaries, keys, deadline, Some(session))
    }

    /// Test-only cache-only runtime: enabled flags with no worker channel, so warm tests can
    /// insert a fixture field directly. Production always goes through `from_experimental`.
    #[doc(hidden)]
    pub fn cache_only(related: bool, summaries: bool) -> Self {
        Self {
            shared: Arc::new(ReprShared {
                enabled: true,
                epoch: AtomicU64::new(1),
                related,
                summaries,
                cache: Mutex::new(FieldCache::default()),
                related_cache: Mutex::new(RelatedCache::default()),
                related_store_budget: AtomicUsize::new(DEFAULT_STORE_BUDGET),
                session_key: related.then(|| Arc::new(SessionKey::generate())),
                tx: Mutex::new(None),
                counters: ReprCounters::default(),
                next_job: AtomicU64::new(1),
                params: FieldParams::v1(),
                keys: GraphKeys::process_keys(),
                deadline: FIELD_DEADLINE,
                in_flight: AtomicUsize::new(0),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
            }),
        }
    }

    /// Stable privacy/masking epoch included in every [`FieldKey`]. It changes only on
    /// secret/revocation/masking or config restart, never on ordinary navigation keys.
    pub fn epoch(&self) -> Epoch {
        Epoch(self.shared.epoch.load(Ordering::Relaxed))
    }

    /// Advance the privacy epoch and drop every cached field (revocation, masking, config load).
    pub fn bump_epoch(&self) -> Epoch {
        let prev = self.shared.epoch.fetch_add(1, Ordering::Relaxed);
        self.clear();
        Epoch(prev.saturating_add(1))
    }

    /// Drop every cached field/related index and any in-flight result for `app` (app Gone).
    pub fn drop_app(&self, app: gorca_model::AppId) {
        let matches_app = |scope: &GraphScope| match scope {
            GraphScope::Surface(k) => k.app == app,
            GraphScope::Desktop | GraphScope::Document(_) => false,
        };
        let mut scopes: Vec<GraphScope> = {
            let cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.entries.keys().copied().filter(matches_app).collect()
        };
        {
            let cache = self
                .shared
                .related_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for scope in cache.entries.keys().copied().filter(matches_app) {
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }
        for scope in scopes {
            self.drop_scope(scope);
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.shared.enabled
    }

    pub fn related_enabled(&self) -> bool {
        self.shared.related
    }

    pub fn summaries_enabled(&self) -> bool {
        self.shared.summaries
    }

    pub fn counters(&self) -> &ReprCounters {
        &self.shared.counters
    }

    pub fn params(&self) -> &FieldParams {
        &self.shared.params
    }

    pub(crate) fn keys(&self) -> GraphKeys {
        self.shared.keys
    }

    pub(crate) fn session_key(&self) -> Option<Arc<SessionKey>> {
        self.shared.session_key.clone()
    }

    pub(crate) fn related_store_budget(&self) -> usize {
        self.shared.related_store_budget.load(Ordering::Relaxed)
    }

    /// Test hook: inject one fault into the next supervised worker job (1 panic, 2 stall).
    #[cfg(test)]
    pub(crate) fn set_test_worker_fault(&self, fault: u8) {
        self.shared.worker_fault.store(fault, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn take_test_worker_fault(&self) -> u8 {
        self.shared.worker_fault.swap(0, Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn take_test_worker_fault_if(&self, expected: u8) -> bool {
        self.shared
            .worker_fault
            .compare_exchange(expected, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }

    /// Test hook: move every Building/query deadline into the past so the Reader-side expiry
    /// transition and timer can be exercised without waiting wall-clock deadlines.
    #[cfg(test)]
    pub(crate) fn force_deadlines_past(&self) {
        let now = Instant::now();
        let past = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for entry in cache.entries.values_mut() {
                if let FieldState::Building { deadline, .. } = &mut entry.state {
                    *deadline = past;
                }
            }
        }
        let mut cache = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for entry in cache.entries.values_mut() {
            if let RelatedState::Building { deadline, .. } = &mut entry.state {
                *deadline = past;
            }
            if let Some(query) = entry.query.as_mut()
                && let QueryState::Pending { deadline, .. } = &mut query.state
            {
                *deadline = past;
            }
        }
    }

    /// Test hook: lower the per-index feature store budget to exercise the partial-index path.
    #[cfg(test)]
    pub(crate) fn set_related_store_budget(&self, budget: usize) {
        self.shared
            .related_store_budget
            .store(budget, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn deadline(&self) -> Duration {
        self.shared.deadline
    }

    pub fn note_safe_off(&self) {
        self.shared
            .counters
            .safe_off
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Diagnostics lines for `gorca ctl status` and `counters.toml [extra]`: counts and bytes
    /// only, never content, keys or vectors (ADR-0036 §4.4).
    #[must_use]
    pub fn counters_extra(&self) -> String {
        let c = self.counters().snapshot();
        format!(
            "repr_field_builds = {}\nrepr_field_hits = {}\nrepr_field_misses = {}\nrepr_field_failures = {}\nrepr_field_stale_drops = {}\nrepr_field_evictions = {}\nrepr_field_nodes = {}\nrepr_field_edges = {}\nrepr_field_bytes = {}\nrepr_field_ms_p99 = {}\nrepr_safe_off = {}\nrepr_related_builds = {}\nrepr_related_queries = {}\nrepr_related_failures = {}\nrepr_vector_entries = {}\nrepr_vector_bytes = {}\nrepr_encode_failures = {}\nrepr_keys_blocked = {}\nrepr_revocations = {}\n",
            c.field_builds,
            c.field_hits,
            c.field_misses,
            c.field_failures,
            c.field_stale_drops,
            c.field_evictions,
            c.field_nodes,
            c.field_edges,
            c.field_bytes,
            c.field_ms_p99,
            c.safe_off,
            c.related_builds,
            c.related_queries,
            c.related_failures,
            c.vector_entries,
            c.vector_bytes,
            c.encode_failures,
            c.keys_blocked,
            c.revocations,
        )
    }

    /// Look up a cached field without changing counters or LRU order (chooser counts/pages).
    pub fn peek(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
    ) -> CacheLookup {
        if !self.shared.enabled {
            return CacheLookup::Disabled;
        }
        let key = FieldKey::new(
            source.scope(),
            source.revision(),
            epoch,
            availability,
            context,
            &self.shared.params,
        );
        let now = Instant::now();
        let (found, expired) = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .peek(&key, now);
        if expired {
            self.shared
                .counters
                .field_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// Look up a warm field for the given source and current vectors without requesting work.
    pub fn lookup(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
    ) -> CacheLookup {
        if !self.shared.enabled {
            return CacheLookup::Disabled;
        }
        let key = FieldKey::new(
            source.scope(),
            source.revision(),
            epoch,
            availability,
            context,
            &self.shared.params,
        );
        let now = Instant::now();
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (found, expired) = cache.lookup(&key, now);
        if expired {
            self.shared
                .counters
                .field_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        match found {
            CacheLookup::Ready(field) => {
                self.shared
                    .counters
                    .field_hits
                    .fetch_add(1, Ordering::Relaxed);
                CacheLookup::Ready(field)
            }
            CacheLookup::Pending | CacheLookup::Disabled | CacheLookup::Failed(_) => found,
            CacheLookup::Missing => {
                self.shared
                    .counters
                    .field_misses
                    .fetch_add(1, Ordering::Relaxed);
                CacheLookup::Missing
            }
        }
    }

    /// Look up a warm field or request a cold build. Returns `Ready` when warm, `Pending` after
    /// queueing, `Failed` when the worker cannot accept the request.
    pub fn lookup_or_request(
        &self,
        source: ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
    ) -> CacheLookup {
        if !self.shared.enabled {
            return CacheLookup::Disabled;
        }
        let scope = source.scope();
        let key = FieldKey::new(
            scope,
            source.revision(),
            epoch,
            availability,
            context,
            &self.shared.params,
        );
        let now = Instant::now();
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (found, expired) = cache.lookup(&key, now);
            if expired {
                self.shared
                    .counters
                    .field_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
            match found {
                CacheLookup::Ready(f) => {
                    self.shared
                        .counters
                        .field_hits
                        .fetch_add(1, Ordering::Relaxed);
                    return CacheLookup::Ready(f);
                }
                CacheLookup::Pending => return CacheLookup::Pending,
                CacheLookup::Failed(err) => {
                    // FieldState::Failed is retried by the next explicit request.
                    let _ = err;
                }
                CacheLookup::Missing | CacheLookup::Disabled => {}
            }
            self.shared
                .counters
                .field_misses
                .fetch_add(1, Ordering::Relaxed);
        }
        let job = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
        let deadline = now + self.shared.deadline;
        let Some(tx) = self.sender() else {
            self.shared
                .counters
                .field_failures
                .fetch_add(1, Ordering::Relaxed);
            return CacheLookup::Failed(ReprError::Unavailable);
        };
        let request = ReprRequest {
            job,
            key,
            source,
            kind: ReprRequestKind::Field,
            deadline,
        };
        if let Ok(()) = tx.try_send(request) {
            {
                let mut cache = self
                    .shared
                    .cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                cache.entries.insert(
                    scope,
                    CacheEntry {
                        key,
                        state: FieldState::Building { job, deadline },
                        bytes: 0,
                        tick: 0,
                    },
                );
                cache.bytes = FieldCache::recompute_bytes(&cache.entries);
            }
            self.shared
                .counters
                .field_builds
                .fetch_add(1, Ordering::Relaxed);
            CacheLookup::Pending
        } else {
            self.shared
                .counters
                .field_failures
                .fetch_add(1, Ordering::Relaxed);
            CacheLookup::Failed(ReprError::Unavailable)
        }
    }

    /// Whether the related feature is actually usable (representation && related && session).
    pub fn related_available(&self) -> bool {
        self.shared.enabled && self.shared.related && self.shared.session_key.is_some()
    }

    fn related_key(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: Availability,
        context: Context,
    ) -> RelatedKey {
        let field_key = FieldKey::new(
            source.scope(),
            source.revision(),
            epoch,
            &availability,
            &context,
            &self.shared.params,
        );
        RelatedKey::from_field(&field_key)
    }

    fn refresh_vector_gauges(&self, cache: &RelatedCache) {
        let mut entries = 0u64;
        let mut bytes = 0u64;
        for entry in cache.entries.values() {
            if let RelatedState::Ready { index, .. } = &entry.state {
                entries = entries
                    .saturating_add(u64::try_from(index.vector_entries()).unwrap_or(u64::MAX));
                bytes =
                    bytes.saturating_add(u64::try_from(index.store_bytes()).unwrap_or(u64::MAX));
            }
        }
        self.shared
            .counters
            .vector_entries
            .store(entries, Ordering::Relaxed);
        self.shared
            .counters
            .vector_bytes
            .store(bytes, Ordering::Relaxed);
    }

    /// Peek a warm related index without touching counters or LRU order.
    pub fn related_peek(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
    ) -> RelatedLookup {
        if !self.shared.enabled || !self.shared.related {
            return RelatedLookup::Disabled;
        }
        let key = self.related_key(source, epoch, *availability, *context);
        let now = Instant::now();
        let (found, expired) = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .peek(&key, now);
        if expired {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// Warm related lookup (touches LRU); never requests work.
    pub fn related_lookup(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
    ) -> RelatedLookup {
        if !self.shared.enabled || !self.shared.related {
            return RelatedLookup::Disabled;
        }
        let key = self.related_key(source, epoch, *availability, *context);
        let now = Instant::now();
        let (found, expired) = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lookup(&key, now);
        if expired {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// Look up a warm related index or queue one RelatedBuild job (latest-wins per scope).
    #[allow(clippy::too_many_arguments)]
    pub fn related_lookup_or_request(
        &self,
        source: ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        current: Option<ReviewNode>,
    ) -> RelatedLookup {
        if !self.shared.enabled || !self.shared.related {
            return RelatedLookup::Disabled;
        }
        if self.shared.session_key.is_none() {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedLookup::Failed(ReprError::Unavailable);
        }
        let scope = source.scope();
        let revision = source.revision();
        let field_key = FieldKey::new(
            scope,
            revision,
            epoch,
            availability,
            context,
            &self.shared.params,
        );
        let key = RelatedKey::from_field(&field_key);
        let now = Instant::now();
        let mut cache = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (found, expired) = cache.lookup(&key, now);
        if expired {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        match found {
            RelatedLookup::Ready(index) => return RelatedLookup::Ready(index),
            RelatedLookup::Pending => return RelatedLookup::Pending,
            RelatedLookup::Failed(_) | RelatedLookup::Missing | RelatedLookup::Disabled => {}
        }
        let Some(tx) = self.sender() else {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedLookup::Failed(ReprError::Unavailable);
        };
        let job = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
        let deadline = now + RELATED_BUILD_DEADLINE;
        let request = ReprRequest {
            job,
            key: field_key,
            source,
            kind: ReprRequestKind::RelatedBuild { current },
            deadline,
        };
        if tx.try_send(request).is_err() {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedLookup::Failed(ReprError::Unavailable);
        }
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        let reserved_bytes = self.shared.related_store_budget.load(Ordering::Relaxed);
        cache.entries.insert(
            scope,
            RelatedEntry {
                key,
                field_key,
                state: RelatedState::Building {
                    job,
                    deadline,
                    reserved_bytes,
                },
                tick,
                query: None,
            },
        );
        cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
        let _ = cache.evict_to_budget(RELATED_CACHE_BUDGET, None);
        self.refresh_vector_gauges(&cache);
        self.shared
            .counters
            .related_builds
            .fetch_add(1, Ordering::Relaxed);
        RelatedLookup::Pending
    }

    /// Look up a warm ranking for `node_index` without requesting work.
    pub fn related_query(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        node_index: u32,
    ) -> RelatedQueryLookup {
        if !self.shared.enabled || !self.shared.related {
            return RelatedQueryLookup::Disabled;
        }
        let key = self.related_key(source, epoch, *availability, *context);
        let now = Instant::now();
        let mut cache = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = cache.entries.get_mut(&key.scope) else {
            return RelatedQueryLookup::Missing;
        };
        if entry.key != key {
            return RelatedQueryLookup::Missing;
        }
        if RelatedCache::expire_building(entry, now) {
            cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedQueryLookup::Failed(ReprError::Timeout);
        }
        if RelatedCache::expire_query(entry, node_index, now) {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        match &entry.state {
            RelatedState::Off | RelatedState::Absent => RelatedQueryLookup::Missing,
            RelatedState::Building { .. } => RelatedQueryLookup::Pending,
            RelatedState::Failed { err, .. } => RelatedQueryLookup::Failed(*err),
            RelatedState::Ready { .. } => match entry.query.as_ref() {
                Some(q) if q.node == node_index => match &q.state {
                    QueryState::Pending { .. } => RelatedQueryLookup::Pending,
                    QueryState::Ready(ranking) => RelatedQueryLookup::Ready(Arc::clone(ranking)),
                    QueryState::Failed(err) => RelatedQueryLookup::Failed(*err),
                },
                _ => RelatedQueryLookup::Missing,
            },
        }
    }

    /// Look up a warm ranking or queue one RelatedQuery job against a ready index.
    pub fn related_query_or_request(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        node_index: u32,
    ) -> RelatedQueryLookup {
        if !self.shared.enabled || !self.shared.related {
            return RelatedQueryLookup::Disabled;
        }
        let key = self.related_key(source, epoch, *availability, *context);
        let now = Instant::now();
        let mut cache = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = cache.entries.get_mut(&key.scope) else {
            return RelatedQueryLookup::Missing;
        };
        if entry.key != key {
            return RelatedQueryLookup::Missing;
        }
        if RelatedCache::expire_building(entry, now) {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
            return RelatedQueryLookup::Failed(ReprError::Timeout);
        }
        if RelatedCache::expire_query(entry, node_index, now) {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        let (field_key, index) = match &entry.state {
            RelatedState::Off | RelatedState::Absent => return RelatedQueryLookup::Missing,
            RelatedState::Building { .. } => return RelatedQueryLookup::Pending,
            RelatedState::Failed { err, .. } => return RelatedQueryLookup::Failed(*err),
            RelatedState::Ready { index, .. } => (entry.field_key, Arc::clone(index)),
        };
        if let Some(q) = entry.query.as_ref()
            && q.node == node_index
        {
            match &q.state {
                QueryState::Ready(ranking) => {
                    return RelatedQueryLookup::Ready(Arc::clone(ranking));
                }
                QueryState::Pending { .. } => return RelatedQueryLookup::Pending,
                QueryState::Failed(_) => {}
            }
        }
        let Some(tx) = self.sender() else {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedQueryLookup::Failed(ReprError::Unavailable);
        };
        let job = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
        let deadline = now + RELATED_QUERY_DEADLINE;
        let request = ReprRequest {
            job,
            key: field_key,
            source: source.clone(),
            kind: ReprRequestKind::RelatedQuery {
                index,
                current: node_index,
            },
            deadline,
        };
        if tx.try_send(request).is_err() {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedQueryLookup::Failed(ReprError::Unavailable);
        }
        entry.query = Some(QueryCache {
            node: node_index,
            state: QueryState::Pending { job, deadline },
        });
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        if let Some(entry) = cache.entries.get_mut(&key.scope) {
            entry.tick = tick;
        }
        self.shared
            .counters
            .related_queries
            .fetch_add(1, Ordering::Relaxed);
        RelatedQueryLookup::Pending
    }

    /// Transition every expired Building/query entry to a typed timeout failure; returns how
    /// many transitions happened. Called by the Reader timer (R-7) and lazily by lookups.
    pub fn expire_deadlines(&self, now: Instant) -> usize {
        let mut expired = 0usize;
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let n = cache.expire_due(now);
            if n > 0 {
                self.shared
                    .counters
                    .field_failures
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
                expired = expired.saturating_add(n);
            }
        }
        {
            let mut cache = self
                .shared
                .related_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let n = cache.expire_due(now);
            if n > 0 {
                self.shared
                    .counters
                    .related_failures
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
                self.refresh_vector_gauges(&cache);
                expired = expired.saturating_add(n);
            }
        }
        expired
    }

    /// Earliest absolute deadline among building fields/related indexes/queries (if any).
    pub fn next_deadline(&self) -> Option<Instant> {
        let field = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_deadline();
        let related = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_deadline();
        match (field, related) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn complete_related(&self, reply: &ReprReply) -> bool {
        let field_key = reply.key();
        let rkey = RelatedKey::from_field(&field_key);
        let scope = field_key.scope;
        let mut cache = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match reply {
            ReprReply::RelatedBuilt {
                job,
                key,
                index,
                query,
            } => {
                let tick = cache.next_tick();
                let Some(entry) = cache.entries.get_mut(&scope) else {
                    return false;
                };
                if entry.key != rkey
                    || !matches!(entry.state, RelatedState::Building { job: j, .. } if j == *job)
                {
                    return false;
                }
                entry.key = rkey;
                entry.field_key = *key;
                entry.state = RelatedState::Ready {
                    rev: key.revision,
                    index: Arc::clone(index),
                };
                entry.query = query.as_ref().map(|(node, ranking)| QueryCache {
                    node: *node,
                    state: QueryState::Ready(Arc::new(ranking.clone())),
                });
                entry.tick = tick;
                cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
                let _ = cache.evict_to_budget(RELATED_CACHE_BUDGET, None);
                self.refresh_vector_gauges(&cache);
                true
            }
            ReprReply::RelatedQueried {
                job,
                key,
                node,
                ranking,
            } => {
                let tick = cache.next_tick();
                let Some(entry) = cache.entries.get_mut(&scope) else {
                    return false;
                };
                if entry.key != rkey
                    || !matches!(entry.state, RelatedState::Ready { rev, .. } if rev == key.revision)
                {
                    return false;
                }
                let Some(query) = entry.query.as_mut() else {
                    return false;
                };
                if query.node != *node
                    || !matches!(query.state, QueryState::Pending { job: j, .. } if j == *job)
                {
                    return false;
                }
                query.state = QueryState::Ready(Arc::new(ranking.clone()));
                entry.tick = tick;
                true
            }
            ReprReply::RelatedBuildFailed { job, key, err } => {
                let Some(entry) = cache.entries.get_mut(&scope) else {
                    return false;
                };
                if entry.key != rkey
                    || !matches!(entry.state, RelatedState::Building { job: j, .. } if j == *job)
                {
                    return false;
                }
                entry.state = RelatedState::Failed {
                    rev: key.revision,
                    err: *err,
                };
                entry.query = None;
                cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
                self.shared
                    .counters
                    .related_failures
                    .fetch_add(1, Ordering::Relaxed);
                self.refresh_vector_gauges(&cache);
                true
            }
            ReprReply::RelatedQueryFailed {
                job,
                key,
                node,
                err,
            } => {
                let Some(entry) = cache.entries.get_mut(&scope) else {
                    return false;
                };
                if entry.key != rkey
                    || !matches!(entry.state, RelatedState::Ready { rev, .. } if rev == key.revision)
                {
                    return false;
                }
                let Some(query) = entry.query.as_mut() else {
                    return false;
                };
                if query.node != *node
                    || !matches!(query.state, QueryState::Pending { job: j, .. } if j == *job)
                {
                    return false;
                }
                query.state = QueryState::Failed(*err);
                self.shared
                    .counters
                    .related_failures
                    .fetch_add(1, Ordering::Relaxed);
                true
            }
            ReprReply::Built { .. } | ReprReply::Failed { .. } => false,
        }
    }

    /// Apply a worker reply. Returns `true` when the reply was accepted (the field or failure
    /// is now visible to warm lookups); stale replies are counted and dropped.
    pub fn complete(&self, reply: &ReprReply) -> bool {
        if !self.shared.enabled {
            return false;
        }
        if reply.is_related() {
            return self.complete_related(reply);
        }
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (accepted, stale) = cache.finish(reply);
            if accepted {
                cache.bytes = FieldCache::recompute_bytes(&cache.entries);
            }
            if stale {
                self.shared
                    .counters
                    .field_stale_drops
                    .fetch_add(1, Ordering::Relaxed);
            }
            if !accepted {
                return false;
            }
            // Use the entry's build start if available? The reply carries no duration; the
            // worker sets the last_ms counter directly (see `note_build_ms`).
            let evicted = cache.evict_to_budget(FIELD_CACHE_BUDGET);
            if evicted > 0 {
                self.shared.counters.field_evictions.fetch_add(
                    u64::try_from(evicted).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
            }
            match reply {
                ReprReply::Built { field, .. } => {
                    self.shared.counters.field_nodes.store(
                        u64::try_from(field.snapshot.node_count()).unwrap_or(u64::MAX),
                        Ordering::Relaxed,
                    );
                    self.shared.counters.field_edges.store(
                        u64::try_from(field.snapshot.edge_count()).unwrap_or(u64::MAX),
                        Ordering::Relaxed,
                    );
                    self.shared.counters.field_bytes.store(
                        u64::try_from(field.estimated_bytes()).unwrap_or(u64::MAX),
                        Ordering::Relaxed,
                    );
                }
                ReprReply::Failed { .. } => {
                    self.shared
                        .counters
                        .field_failures
                        .fetch_add(1, Ordering::Relaxed);
                }
                ReprReply::RelatedBuilt { .. }
                | ReprReply::RelatedQueried { .. }
                | ReprReply::RelatedBuildFailed { .. }
                | ReprReply::RelatedQueryFailed { .. } => return false,
            }
        }
        true
    }

    /// Insert a ready field directly (tests and warm fixtures). Returns the evicted count.
    pub fn insert_ready(&self, field: Arc<ScopeField>) -> usize {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let scope = field.snapshot.scope();
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        cache.entries.insert(
            scope,
            CacheEntry {
                key: field.key,
                bytes: field.estimated_bytes(),
                state: FieldState::Ready {
                    key: field.key,
                    field,
                },
                tick,
            },
        );
        cache.bytes = FieldCache::recompute_bytes(&cache.entries);
        let evicted = cache.evict_to_budget(FIELD_CACHE_BUDGET);
        if evicted > 0 {
            self.shared.counters.field_evictions.fetch_add(
                u64::try_from(evicted).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        evicted
    }

    /// Cached field for `scope` if its key is exactly `key` (tests/diagnostics).
    pub fn cached(&self, key: &FieldKey) -> CacheLookup {
        if !self.shared.enabled {
            return CacheLookup::Disabled;
        }
        self.shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lookup(key, Instant::now())
            .0
    }

    /// Total bytes charged against the field cache budget.
    pub fn cached_bytes(&self) -> usize {
        self.shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
    }

    /// Number of cached ready fields.
    pub fn cached_entries(&self) -> usize {
        self.shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .values()
            .filter(|e| matches!(e.state, FieldState::Ready { .. }))
            .count()
    }

    /// Drop a scope's cached/building field and related index (scope close, app Gone, doc
    /// closed, revocation).
    pub fn drop_scope(&self, scope: GraphScope) {
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if cache.entries.remove(&scope).is_some() {
                cache.bytes = FieldCache::recompute_bytes(&cache.entries);
            }
        }
        let mut rel = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rel.remove_scope(scope).is_some() {
            self.shared
                .counters
                .revocations
                .fetch_add(1, Ordering::Relaxed);
        }
        self.refresh_vector_gauges(&rel);
    }

    /// Drop every cached field, related index and query (privacy epoch bump, masking, config
    /// reload). Dropped related indexes are counted as revocations.
    pub fn clear(&self) {
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.entries.clear();
            cache.bytes = 0;
        }
        let mut rel = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dropped = rel.clear();
        if dropped > 0 {
            self.shared.counters.revocations.fetch_add(
                u64::try_from(dropped).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        self.refresh_vector_gauges(&rel);
    }

    /// Record a field build duration for diagnostics (milliseconds).
    pub(crate) fn note_build_ms(&self, ms: u64) {
        // A single scalar p99 slot: max of the latest completed build, bounded for diagnostics.
        let prev = self.shared.counters.field_ms_p99.load(Ordering::Relaxed);
        self.shared
            .counters
            .field_ms_p99
            .store(prev.max(ms), Ordering::Relaxed);
    }

    /// Worker-side wrapper around one job (used by tests with a deterministic fixture).
    pub fn run_job_now(&self, request: ReprRequest) -> ReprReply {
        worker::run_single_job(request, self)
    }

    fn sender(&self) -> Option<mpsc::Sender<ReprRequest>> {
        self.shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Install a fresh worker request sender after an unexpected worker exit (supervisor only).
    pub(crate) fn install_worker_sender(&self, tx: Option<mpsc::Sender<ReprRequest>>) {
        *self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = tx;
    }

    /// Fail every in-flight field/related/query cache entry after the worker exits unexpectedly
    /// and reset the in-flight gauge so a restarted worker starts from a clean queue.
    pub(crate) fn fail_in_flight(&self, err: ReprError) -> usize {
        let mut failed = 0usize;
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let n = cache.fail_building(err);
            if n > 0 {
                cache.bytes = FieldCache::recompute_bytes(&cache.entries);
                self.shared
                    .counters
                    .field_failures
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
            }
            failed = failed.saturating_add(n);
        }
        {
            let mut cache = self
                .shared
                .related_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let n = cache.fail_in_flight(err);
            if n > 0 {
                cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
                self.shared
                    .counters
                    .related_failures
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
                self.refresh_vector_gauges(&cache);
            }
            failed = failed.saturating_add(n);
        }
        self.shared.in_flight.store(0, Ordering::Relaxed);
        failed
    }

    /// Whether a worker channel is wired (tests can assert flag-off has none).
    pub fn has_worker_channel(&self) -> bool {
        self.sender().is_some()
    }

    /// Whether any request is queued or in flight (test helper for storm bounds).
    pub fn in_flight(&self) -> usize {
        self.shared.in_flight.load(Ordering::Relaxed)
    }

    pub(crate) fn bump_in_flight(&self) {
        self.shared.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn drop_in_flight(&self) {
        let _ = self
            .shared
            .in_flight
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
    }
}

/// Build a key for a fixture field with the standard test availability/context.
#[doc(hidden)]
pub fn fixture_key(
    snapshot: &GraphSnapshot,
    epoch: Epoch,
    availability: &Availability,
    context: &Context,
) -> FieldKey {
    FieldKey::new(
        snapshot.scope,
        snapshot.revision,
        epoch,
        availability,
        context,
        &FieldParams::v1(),
    )
}

/// Build a ready [`ScopeField`] from a fixture snapshot synchronously (tests and warm fixtures).
pub fn fixture_scope_field(
    snapshot: &GraphSnapshot,
    targets: Vec<ScopeNodeRef>,
    epoch: Epoch,
    availability: &Availability,
    context: &Context,
) -> Option<Arc<ScopeField>> {
    let key = fixture_key(snapshot, epoch, availability, context);
    let params = FieldParams::v1();
    let field = gorca_represent::build_field(snapshot, *availability, *context, &params);
    let rev = field.revision();
    Some(Arc::new(ScopeField {
        key,
        snapshot: Arc::new(field),
        targets: targets.into(),
        rev,
        epoch,
    }))
}
