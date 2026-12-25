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
mod semantic_alt;
#[cfg(test)]
mod tests;
mod vectors;
mod worker;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use gorca_config::ExperimentalSettings;
use gorca_content::{
    LEARNED_RANK_VERSION, LearnedOperators, PackSummary, SEMANTIC_ALT_VERSION, SemanticAlt,
    WeightPack, WeightsError,
};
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
pub use gorca_content::{SemanticAltKind, SemanticAltParams};
pub use related::{
    CONTENT_INDEX_VERSION, CONTENT_INDEX_VERSION_LEARNED, CONTENT_INDEX_VERSION_LEARNED_V2,
    RELATED_BUILD_DEADLINE, RELATED_QUERY_DEADLINE, RELATED_V1_VERSION, RelatedIndex, RelatedKey,
    RelatedNode, RelatedRanking,
};
pub use worker::{run_worker, run_worker_job, run_worker_supervised};

#[cfg(test)]
pub(crate) fn test_synthetic_content_index(
    views: Vec<Option<gorca_content::ViewSet>>,
) -> RelatedIndex {
    related::test_synthetic_content_index(views)
}

#[cfg(test)]
pub(crate) fn test_synthetic_content_index_with_targets(
    views: Vec<Option<gorca_content::ViewSet>>,
    targets: Vec<ScopeNodeRef>,
    key: RelatedKey,
) -> RelatedIndex {
    related::test_synthetic_content_index_with_targets(views, targets, key)
}

/// Field cache budget (ADR-0036 §5.3): 32 MiB.
pub const FIELD_CACHE_BUDGET: usize = 32 * 1024 * 1024;
/// Interactive deadline of one field build (ADR-0036 §5.3).
pub const FIELD_DEADLINE: Duration = Duration::from_millis(250);
/// Bounded request queue between the Reader and the single worker.
pub const REPR_REQUEST_QUEUE: usize = 16;
/// Related-store budget across cached scopes (ADR-0036 §3.8): 96 MiB.
pub const RELATED_CACHE_BUDGET: usize = DEFAULT_STORE_BUDGET;
/// Content-overlay side-cache budget (ADR-0037 §3.11): 16 MiB.
pub const CONTENT_OVERLAY_BUDGET: usize = 16 * 1024 * 1024;
/// Interactive deadline of one semantic-alternative job (ADR-0037 §3.7): 250 ms.
pub const SEMANTIC_ALT_DEADLINE: Duration = Duration::from_millis(250);
/// Retention of failed semantic-alternative cache entries before lazy expiry/retry.
const SEMANTIC_ALT_FAILED_RETENTION: Duration = Duration::from_secs(30);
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

    /// Whether two keys denote the same build inputs. The source revision is deliberately
    /// excluded: live mirrors bump it on every write, while a ready field can be served
    /// stale-while-rebuilding (ADR-0036 §5.2 stale-while-rebuild).
    #[must_use]
    pub fn compatible(&self, other: &FieldKey) -> bool {
        self.scope == other.scope
            && self.epoch == other.epoch
            && self.avail_mask == other.avail_mask
            && self.availability == other.availability
            && self.context == other.context
            && self.params_version == other.params_version
    }
}

/// What one worker job does (ADR-0036 §5.2).
#[derive(Clone, Debug)]
pub enum ReprRequestKind {
    /// Build the presentation field for the scope.
    Field,
    /// Build the related index for the scope and optionally rank `current`.
    RelatedBuild {
        current: Option<ReviewNode>,
        /// Cache headroom reserved for this build (caps the learned projection cache).
        budget_bytes: usize,
    },
    /// Rank one block against an already built warm related index.
    RelatedQuery {
        index: Arc<RelatedIndex>,
        current: u32,
    },
    /// Compute the separately scored semantic alternative for one Uncovered node.
    SemanticAlternative {
        field: Arc<ScopeField>,
        index: Option<Arc<RelatedIndex>>,
        field_node: u32,
        related_node: Option<u32>,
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
    SemanticAltDone {
        job: u64,
        key: FieldKey,
        node: u32,
        alt: Option<SemanticAlt>,
    },
    SemanticAltFailed {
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
            | Self::RelatedQueryFailed { key, .. }
            | Self::SemanticAltDone { key, .. }
            | Self::SemanticAltFailed { key, .. } => *key,
        }
    }
    pub fn job(&self) -> u64 {
        match self {
            Self::Built { job, .. }
            | Self::Failed { job, .. }
            | Self::RelatedBuilt { job, .. }
            | Self::RelatedQueried { job, .. }
            | Self::RelatedBuildFailed { job, .. }
            | Self::RelatedQueryFailed { job, .. }
            | Self::SemanticAltDone { job, .. }
            | Self::SemanticAltFailed { job, .. } => *job,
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

    /// Whether this reply belongs to the semantic-alternative side cache.
    pub fn is_semantic_alt(&self) -> bool {
        matches!(
            self,
            Self::SemanticAltDone { .. } | Self::SemanticAltFailed { .. }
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

/// What [`RepresentationRuntime::expire_deadlines`] transitioned. A fatal transition (a cold
/// build, related build/query or semantic alternative ran out of time) leaves an open preview
/// chooser unavailable; a pending stale-while-rebuild refresh expiring keeps the Ready field
/// served and is not a reason to retry or re-arm the chooser timer.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ExpiredDeadlines {
    pub fatal: usize,
    pub pending: usize,
}

/// One in-flight stale-while-rebuild job attached to an entry that still has a `Ready` field.
#[derive(Copy, Clone, Debug)]
struct PendingField {
    job: u64,
    deadline: Instant,
}

struct CacheEntry {
    key: FieldKey,
    state: FieldState,
    pending: Option<PendingField>,
    bytes: usize,
    tick: u64,
}

/// Result of applying one worker reply to the field cache.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum FieldFinish {
    /// A built field (cold or stale-while-rebuild) became Ready.
    Built,
    /// A cold build failed and is now visible as Failed.
    Failed,
    /// A stale-while-rebuild failed; the previous Ready field remains visible.
    KeptReady,
    /// The reply does not match the current entry/job and was dropped.
    Stale,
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

    fn expire_building(entry: &mut CacheEntry, now: Instant) -> bool {
        let FieldState::Building { deadline, .. } = entry.state else {
            return false;
        };
        if now >= deadline + READER_DEADLINE_GRACE {
            let key = entry.key;
            entry.bytes = 0;
            entry.state = FieldState::Failed {
                key,
                err: ReprError::Timeout,
            };
            entry.pending = None;
            true
        } else {
            false
        }
    }

    fn expire_pending(entry: &mut CacheEntry, now: Instant) -> bool {
        let Some(pending) = entry.pending else {
            return false;
        };
        if now >= pending.deadline + READER_DEADLINE_GRACE {
            entry.pending = None;
            true
        } else {
            false
        }
    }

    fn peek(&mut self, key: &FieldKey, now: Instant) -> (CacheLookup, bool) {
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (CacheLookup::Missing, false);
        };
        if !entry.key.compatible(key) {
            return (CacheLookup::Missing, false);
        }
        let expired_building = Self::expire_building(entry, now);
        let expired_pending = Self::expire_pending(entry, now);
        if expired_building {
            return (CacheLookup::Failed(ReprError::Timeout), true);
        }
        let lookup = match &entry.state {
            FieldState::Off | FieldState::Empty => CacheLookup::Missing,
            FieldState::Building { .. } => CacheLookup::Pending,
            FieldState::Ready { field, .. } => CacheLookup::Ready(Arc::clone(field)),
            FieldState::Failed { err, .. } => CacheLookup::Failed(*err),
        };
        (lookup, expired_pending)
    }

    fn lookup(&mut self, key: &FieldKey, now: Instant) -> (CacheLookup, bool) {
        let tick = self.next_tick();
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (CacheLookup::Missing, false);
        };
        if !entry.key.compatible(key) {
            return (CacheLookup::Missing, false);
        }
        let expired_building = Self::expire_building(entry, now);
        let expired_pending = Self::expire_pending(entry, now);
        if expired_building {
            return (CacheLookup::Failed(ReprError::Timeout), true);
        }
        let lookup = match &entry.state {
            FieldState::Off | FieldState::Empty => CacheLookup::Missing,
            FieldState::Building { .. } => CacheLookup::Pending,
            FieldState::Ready { field, .. } => {
                entry.tick = tick;
                CacheLookup::Ready(Arc::clone(field))
            }
            FieldState::Failed { err, .. } => CacheLookup::Failed(*err),
        };
        (lookup, expired_pending)
    }

    fn lookup_exact(&mut self, key: &FieldKey, now: Instant) -> (CacheLookup, bool) {
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return (CacheLookup::Missing, false);
        };
        if entry.key != *key {
            return (CacheLookup::Missing, false);
        }
        let expired_building = Self::expire_building(entry, now);
        let expired_pending = Self::expire_pending(entry, now);
        if expired_building {
            return (CacheLookup::Failed(ReprError::Timeout), true);
        }
        let lookup = match &entry.state {
            FieldState::Off | FieldState::Empty => CacheLookup::Missing,
            FieldState::Building { .. } => CacheLookup::Pending,
            FieldState::Ready { field, .. } => CacheLookup::Ready(Arc::clone(field)),
            FieldState::Failed { err, .. } => CacheLookup::Failed(*err),
        };
        (lookup, expired_pending)
    }

    fn expire_due(&mut self, now: Instant) -> (usize, usize) {
        let mut fatal = 0usize;
        let mut pending = 0usize;
        for entry in self.entries.values_mut() {
            if Self::expire_building(entry, now) {
                fatal = fatal.saturating_add(1);
            }
            // Clearing an expired stale-while-rebuild job keeps the Ready field visible, so it
            // is not a fatal Reader-side deadline for an open chooser; the caller still learns
            // that the pending refresh expired so it can stop retrying.
            if Self::expire_pending(entry, now) {
                pending = pending.saturating_add(1);
            }
        }
        if fatal > 0 {
            self.bytes = Self::recompute_bytes(&self.entries);
        }
        (fatal, pending)
    }

    fn fail_building(&mut self, err: ReprError) -> usize {
        let mut failed = 0usize;
        for entry in self.entries.values_mut() {
            let key = entry.key;
            if let FieldState::Building { .. } = entry.state {
                entry.state = FieldState::Failed { key, err };
                entry.bytes = 0;
                entry.pending = None;
                failed = failed.saturating_add(1);
            } else if entry.pending.take().is_some() {
                // A stale-while-rebuild failure leaves the last Ready field in place; only the
                // in-flight job is failed so the next lookup can retry.
                failed = failed.saturating_add(1);
            }
        }
        failed
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|e| {
                let building = match e.state {
                    FieldState::Building { deadline, .. } => Some(deadline),
                    FieldState::Off
                    | FieldState::Empty
                    | FieldState::Ready { .. }
                    | FieldState::Failed { .. } => None,
                };
                let pending = e.pending.map(|p| p.deadline);
                match (building, pending) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            })
            .min()
    }

    fn finish(&mut self, reply: &ReprReply) -> FieldFinish {
        let key = reply.key();
        let Some(entry) = self.entries.get_mut(&key.scope) else {
            return FieldFinish::Stale;
        };
        if !entry.key.compatible(&key) {
            return FieldFinish::Stale;
        }
        let job = reply.job();
        let cold = matches!(entry.state, FieldState::Building { job: j, .. } if j == job);
        let pending = entry.pending.is_some_and(|p| p.job == job);
        if !cold && !pending {
            return FieldFinish::Stale;
        }
        let old_tick = entry.tick;
        let outcome = match reply {
            ReprReply::Built { field, .. } => {
                if !entry.key.compatible(&field.key) {
                    return FieldFinish::Stale;
                }
                entry.key = field.key;
                entry.bytes = field.estimated_bytes();
                entry.state = FieldState::Ready {
                    key: field.key,
                    field: Arc::clone(field),
                };
                entry.pending = None;
                FieldFinish::Built
            }
            ReprReply::Failed { err, .. } => {
                entry.pending = None;
                if cold {
                    let key = entry.key;
                    entry.bytes = 0;
                    entry.state = FieldState::Failed { key, err: *err };
                    FieldFinish::Failed
                } else {
                    // A failed stale-while-rebuild job keeps the last Ready field and its key.
                    // The next lookup retries; an open chooser is not forced to spin.
                    FieldFinish::KeptReady
                }
            }
            ReprReply::RelatedBuilt { .. }
            | ReprReply::RelatedQueried { .. }
            | ReprReply::RelatedBuildFailed { .. }
            | ReprReply::RelatedQueryFailed { .. }
            | ReprReply::SemanticAltDone { .. }
            | ReprReply::SemanticAltFailed { .. } => return FieldFinish::Stale,
        };
        entry.tick = old_tick;
        let tick = self.tick_after(old_tick);
        if let Some(e) = self.entries.get_mut(&key.scope) {
            e.tick = tick;
        }
        outcome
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

/// Eligible-node counts per content view for `info.coverage` (ADR-0037 §4.1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ContentViewCounts {
    pub text: u32,
    pub structure: u32,
    pub layout: u32,
    pub code: u32,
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
    /// Content backend counters (ADR-0037 §4.4); all zero when semantic_graph is off.
    pub views_text_entries: AtomicU64,
    pub views_text_bytes: AtomicU64,
    pub views_struct_entries: AtomicU64,
    pub views_struct_bytes: AtomicU64,
    pub views_layout_entries: AtomicU64,
    pub views_layout_bytes: AtomicU64,
    pub views_code_entries: AtomicU64,
    pub views_code_bytes: AtomicU64,
    pub content_builds: AtomicU64,
    pub content_queries: AtomicU64,
    pub content_failures: AtomicU64,
    pub enrich_queries: AtomicU64,
    pub enrich_inferred: AtomicU64,
    pub graph_edges: AtomicU64,
    pub semantic_alt_queries: AtomicU64,
    pub semantic_alt_hits: AtomicU64,
    pub content_evictions: AtomicU64,
    pub content_safe_off: AtomicU64,
    /// Learned weights counters (ADR-0039 §6/§7); zero when `learned_weights` is off.
    pub learned_pack_failures: AtomicU64,
    pub learned_queries: AtomicU64,
    pub learned_fallbacks: AtomicU64,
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
    pub views_text_entries: u64,
    pub views_text_bytes: u64,
    pub views_struct_entries: u64,
    pub views_struct_bytes: u64,
    pub views_layout_entries: u64,
    pub views_layout_bytes: u64,
    pub views_code_entries: u64,
    pub views_code_bytes: u64,
    pub content_builds: u64,
    pub content_queries: u64,
    pub content_failures: u64,
    pub enrich_queries: u64,
    pub enrich_inferred: u64,
    pub graph_edges: u64,
    pub semantic_alt_queries: u64,
    pub semantic_alt_hits: u64,
    pub content_evictions: u64,
    pub content_safe_off: u64,
    pub learned_pack_failures: u64,
    pub learned_queries: u64,
    pub learned_fallbacks: u64,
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
            views_text_entries: g(&self.views_text_entries),
            views_text_bytes: g(&self.views_text_bytes),
            views_struct_entries: g(&self.views_struct_entries),
            views_struct_bytes: g(&self.views_struct_bytes),
            views_layout_entries: g(&self.views_layout_entries),
            views_layout_bytes: g(&self.views_layout_bytes),
            views_code_entries: g(&self.views_code_entries),
            views_code_bytes: g(&self.views_code_bytes),
            content_builds: g(&self.content_builds),
            content_queries: g(&self.content_queries),
            content_failures: g(&self.content_failures),
            enrich_queries: g(&self.enrich_queries),
            enrich_inferred: g(&self.enrich_inferred),
            graph_edges: g(&self.graph_edges),
            semantic_alt_queries: g(&self.semantic_alt_queries),
            semantic_alt_hits: g(&self.semantic_alt_hits),
            content_evictions: g(&self.content_evictions),
            content_safe_off: g(&self.content_safe_off),
            learned_pack_failures: g(&self.learned_pack_failures),
            learned_queries: g(&self.learned_queries),
            learned_fallbacks: g(&self.learned_fallbacks),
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

    fn evict_to_budget(&mut self, budget: usize, keep: Option<GraphScope>) -> (usize, usize) {
        let mut evicted = 0usize;
        let mut content_evicted = 0usize;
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
                if index.is_content() {
                    content_evicted = content_evicted.saturating_add(1);
                }
            }
        }
        self.bytes = Self::recompute_bytes(&self.entries);
        (evicted, content_evicted)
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

/// Result of a semantic-alternative side-cache lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SemanticAltLookup {
    Ready(Option<SemanticAlt>),
    Pending,
    Failed(ReprError),
    Missing,
    Disabled,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct SemanticAltKey {
    field: FieldKey,
    node: u32,
    params_version: &'static str,
    content_version: &'static str,
}

#[derive(Clone, Debug)]
enum SemanticAltState {
    Pending { job: u64, deadline: Instant },
    Ready(Option<SemanticAlt>),
    Failed { err: ReprError, at: Instant },
}

#[derive(Clone, Debug)]
struct SemanticAltEntry {
    state: SemanticAltState,
    tick: u64,
}

#[derive(Default)]
struct SemanticAltCache {
    entries: HashMap<SemanticAltKey, SemanticAltEntry>,
    bytes: usize,
    tick: u64,
}

impl SemanticAltCache {
    fn entry_bytes() -> usize {
        std::mem::size_of::<SemanticAltKey>() + std::mem::size_of::<SemanticAltEntry>() + 16
    }

    fn recompute_bytes(&self) -> usize {
        self.entries.len().saturating_mul(Self::entry_bytes())
    }

    fn expire_pending(entry: &mut SemanticAltEntry, now: Instant) -> bool {
        let SemanticAltState::Pending { deadline, .. } = entry.state else {
            return false;
        };
        if now >= deadline + READER_DEADLINE_GRACE {
            entry.state = SemanticAltState::Failed {
                err: ReprError::Timeout,
                at: now,
            };
            true
        } else {
            false
        }
    }

    fn failed_expired(entry: &SemanticAltEntry, now: Instant) -> bool {
        match entry.state {
            SemanticAltState::Failed { at, .. } => now >= at + SEMANTIC_ALT_FAILED_RETENTION,
            SemanticAltState::Pending { .. } | SemanticAltState::Ready(_) => false,
        }
    }

    fn lookup(&mut self, key: &SemanticAltKey, now: Instant) -> (SemanticAltLookup, bool) {
        let Some(entry) = self.entries.get_mut(key) else {
            return (SemanticAltLookup::Missing, false);
        };
        if Self::expire_pending(entry, now) {
            self.bytes = self.recompute_bytes();
            return (SemanticAltLookup::Failed(ReprError::Timeout), true);
        }
        if Self::failed_expired(entry, now) {
            self.entries.remove(key);
            self.bytes = self.recompute_bytes();
            return (SemanticAltLookup::Missing, true);
        }
        let found = match &entry.state {
            SemanticAltState::Pending { .. } => SemanticAltLookup::Pending,
            SemanticAltState::Ready(alt) => SemanticAltLookup::Ready(*alt),
            SemanticAltState::Failed { err, .. } => SemanticAltLookup::Failed(*err),
        };
        if matches!(found, SemanticAltLookup::Ready(_)) {
            let tick = self.tick.saturating_add(1);
            self.tick = tick;
            entry.tick = tick;
        }
        (found, false)
    }

    fn insert_pending(&mut self, key: SemanticAltKey, job: u64, deadline: Instant) {
        let tick = self.tick.saturating_add(1);
        self.tick = tick;
        self.entries.insert(
            key,
            SemanticAltEntry {
                state: SemanticAltState::Pending { job, deadline },
                tick,
            },
        );
        self.bytes = self.recompute_bytes();
    }

    fn evict_to_budget(&mut self, budget: usize, keep: Option<SemanticAltKey>) {
        while self.bytes > budget {
            // Failed and Pending entries are retired before Ready values; oldest tick first.
            // If the budget is smaller than one entry, even `keep` is dropped so the logical
            // cap holds over every state.
            let mut best: Option<(u8, u64, SemanticAltKey)> = None;
            for (key, entry) in &self.entries {
                if Some(*key) == keep {
                    continue;
                }
                let rank = match entry.state {
                    SemanticAltState::Failed { .. } => 0u8,
                    SemanticAltState::Pending { .. } => 1,
                    SemanticAltState::Ready(_) => 2,
                };
                if best.is_none_or(|(r, tick, _)| (rank, entry.tick) < (r, tick)) {
                    best = Some((rank, entry.tick, *key));
                }
            }
            let victim = best.map(|(_, _, key)| key).or_else(|| {
                self.entries
                    .iter()
                    .min_by_key(|(_, entry)| {
                        let rank = match entry.state {
                            SemanticAltState::Failed { .. } => 0u8,
                            SemanticAltState::Pending { .. } => 1,
                            SemanticAltState::Ready(_) => 2,
                        };
                        (rank, entry.tick)
                    })
                    .map(|(key, _)| *key)
            });
            let Some(key) = victim else {
                break;
            };
            self.entries.remove(&key);
            self.bytes = self.recompute_bytes();
        }
    }

    fn expire_due(&mut self, now: Instant) -> usize {
        let mut expired = 0usize;
        let mut remove: Vec<SemanticAltKey> = Vec::new();
        for (key, entry) in &mut self.entries {
            if Self::expire_pending(entry, now) {
                expired = expired.saturating_add(1);
            }
            if Self::failed_expired(entry, now) {
                remove.push(*key);
            }
        }
        for key in remove {
            self.entries.remove(&key);
            expired = expired.saturating_add(1);
        }
        if expired > 0 {
            self.bytes = self.recompute_bytes();
        }
        expired
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|entry| match entry.state {
                SemanticAltState::Pending { deadline, .. } => Some(deadline),
                SemanticAltState::Failed { at, .. } => Some(at + SEMANTIC_ALT_FAILED_RETENTION),
                SemanticAltState::Ready(_) => None,
            })
            .min()
    }

    fn remove_scope(&mut self, scope: GraphScope) -> usize {
        let before = self.entries.len();
        self.entries.retain(|key, _| key.field.scope != scope);
        let removed = before.saturating_sub(self.entries.len());
        if removed > 0 {
            self.bytes = self.recompute_bytes();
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
        let now = Instant::now();
        let mut failed = 0usize;
        for entry in self.entries.values_mut() {
            if matches!(entry.state, SemanticAltState::Pending { .. }) {
                entry.state = SemanticAltState::Failed { err, at: now };
                failed = failed.saturating_add(1);
            }
        }
        failed
    }
}

struct ActiveJob {
    job: u64,
    scope: GraphScope,
    cancel: Arc<AtomicBool>,
}

#[allow(clippy::struct_excessive_bools)]
struct ReprShared {
    enabled: bool,
    epoch: AtomicU64,
    related: bool,
    summaries: bool,
    semantic_graph: bool,
    semantic_alternative: bool,
    map_surface: bool,
    /// `experimental.learned_weights` requested on the content backend.
    learned_weights: bool,
    /// Explicit `install_learned_pack` allowed to activate without the config flag (test
    /// helpers); production sets it only when the config flag is on.
    learned_install_allowed: bool,
    /// Verified learned operators (`learned.v1`), absent until a pack is installed.
    learned: ArcSwapOption<LearnedOperators>,
    cache: Mutex<FieldCache>,
    related_cache: Mutex<RelatedCache>,
    semantic_alt_cache: Mutex<SemanticAltCache>,
    related_store_budget: AtomicUsize,
    session_key: Option<Arc<SessionKey>>,
    tx: Mutex<Option<mpsc::Sender<ReprRequest>>>,
    counters: ReprCounters,
    next_job: AtomicU64,
    params: FieldParams,
    keys: GraphKeys,
    deadline: Duration,
    in_flight: AtomicUsize,
    active_job: Mutex<Option<ActiveJob>>,
    /// Wakes the supervisor so revoked pending/active requests are cancelled promptly.
    revocation_notify: tokio::sync::Notify,
    /// True after any scope drop or global clear (used to distinguish uncached direct test
    /// requests from runtime-tracked requests whose cache entry was revoked).
    has_revocation: AtomicBool,
    /// Test-only fault injection for the supervised worker (0 none, 1 panic, 2 stall, 4 detached
    /// blocking wait observing cancellation).
    #[cfg(test)]
    worker_fault: std::sync::atomic::AtomicU8,
    /// Test-only count of detached blocking jobs that observed cancellation.
    #[cfg(test)]
    test_blocking_cancelled: AtomicU64,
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
            .field("semantic_graph", &self.shared.semantic_graph)
            .field("semantic_alternative", &self.shared.semantic_alternative)
            .field("learned_weights", &self.shared.learned_weights)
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
                semantic_graph: false,
                semantic_alternative: false,
                map_surface: false,
                learned_weights: false,
                learned_install_allowed: false,
                learned: ArcSwapOption::from(None),
                cache: Mutex::new(FieldCache::default()),
                related_cache: Mutex::new(RelatedCache::default()),
                semantic_alt_cache: Mutex::new(SemanticAltCache::default()),
                related_store_budget: AtomicUsize::new(DEFAULT_STORE_BUDGET),
                session_key: None,
                tx: Mutex::new(None),
                counters: ReprCounters::default(),
                next_job: AtomicU64::new(1),
                params: FieldParams::v1(),
                keys: GraphKeys::process_keys(),
                deadline: FIELD_DEADLINE,
                in_flight: AtomicUsize::new(0),
                active_job: Mutex::new(None),
                revocation_notify: tokio::sync::Notify::new(),
                has_revocation: AtomicBool::new(false),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                test_blocking_cancelled: AtomicU64::new(0),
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
        Self::enabled_full(
            settings.related_effective(),
            settings.summaries_effective(),
            settings.semantic_graph_effective(),
            settings.semantic_alternative_effective(),
            settings.map_surface_effective(),
            settings.learned_weights,
            false,
            keys,
            FIELD_DEADLINE,
            (settings.related || settings.semantic_graph).then(SessionKey::generate),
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
        Self::enabled_full(
            related, summaries, false, false, false, false, false, keys, deadline, session,
        )
    }

    /// Enabled runtime with the content backend flag and an explicit session key (tests).
    #[doc(hidden)]
    pub fn enabled_content_with_session(
        related: bool,
        summaries: bool,
        semantic_graph: bool,
        keys: GraphKeys,
        deadline: Duration,
        session: SessionKey,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        Self::enabled_full(
            related,
            summaries,
            semantic_graph,
            false,
            false,
            false,
            semantic_graph,
            keys,
            deadline,
            Some(session),
        )
    }

    /// Enabled runtime with the semantic backend flags and an explicit session key (tests).
    #[doc(hidden)]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn enabled_semantic_with_session(
        related: bool,
        summaries: bool,
        semantic_graph: bool,
        semantic_alternative: bool,
        keys: GraphKeys,
        deadline: Duration,
        session: SessionKey,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        Self::enabled_full(
            related,
            summaries,
            semantic_graph,
            semantic_alternative,
            false,
            false,
            semantic_graph,
            keys,
            deadline,
            Some(session),
        )
    }

    fn enabled_inner(
        related: bool,
        summaries: bool,
        keys: GraphKeys,
        deadline: Duration,
        session: Option<SessionKey>,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        Self::enabled_full(
            related, summaries, false, false, false, false, false, keys, deadline, session,
        )
    }

    #[allow(clippy::fn_params_excessive_bools, clippy::too_many_arguments)]
    fn enabled_full(
        related: bool,
        summaries: bool,
        semantic_graph: bool,
        semantic_alternative: bool,
        map_surface: bool,
        learned_weights: bool,
        learned_install_allowed: bool,
        keys: GraphKeys,
        deadline: Duration,
        session: Option<SessionKey>,
    ) -> (Self, Option<mpsc::Receiver<ReprRequest>>) {
        let (tx, rx) = mpsc::channel(REPR_REQUEST_QUEUE);
        let session_key = if related || semantic_graph {
            session.map(Arc::new)
        } else {
            None
        };
        let rt = Self {
            shared: Arc::new(ReprShared {
                enabled: true,
                epoch: AtomicU64::new(1),
                related,
                summaries,
                semantic_graph,
                semantic_alternative,
                map_surface,
                learned_weights: learned_weights && semantic_graph,
                learned_install_allowed: learned_install_allowed && semantic_graph,
                learned: ArcSwapOption::from(None),
                cache: Mutex::new(FieldCache::default()),
                related_cache: Mutex::new(RelatedCache::default()),
                semantic_alt_cache: Mutex::new(SemanticAltCache::default()),
                related_store_budget: AtomicUsize::new(DEFAULT_STORE_BUDGET),
                session_key,
                tx: Mutex::new(Some(tx)),
                counters: ReprCounters::default(),
                next_job: AtomicU64::new(1),
                params: FieldParams::v1(),
                keys,
                deadline,
                in_flight: AtomicUsize::new(0),
                active_job: Mutex::new(None),
                revocation_notify: tokio::sync::Notify::new(),
                has_revocation: AtomicBool::new(false),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                test_blocking_cancelled: AtomicU64::new(0),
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
                semantic_graph: false,
                semantic_alternative: false,
                map_surface: false,
                learned_weights: false,
                learned_install_allowed: false,
                learned: ArcSwapOption::from(None),
                cache: Mutex::new(FieldCache::default()),
                related_cache: Mutex::new(RelatedCache::default()),
                semantic_alt_cache: Mutex::new(SemanticAltCache::default()),
                related_store_budget: AtomicUsize::new(DEFAULT_STORE_BUDGET),
                session_key: related.then(|| Arc::new(SessionKey::generate())),
                tx: Mutex::new(None),
                counters: ReprCounters::default(),
                next_job: AtomicU64::new(1),
                params: FieldParams::v1(),
                keys: GraphKeys::process_keys(),
                deadline: FIELD_DEADLINE,
                in_flight: AtomicUsize::new(0),
                active_job: Mutex::new(None),
                revocation_notify: tokio::sync::Notify::new(),
                has_revocation: AtomicBool::new(false),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                test_blocking_cancelled: AtomicU64::new(0),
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
        {
            let cache = self
                .shared
                .semantic_alt_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for scope in cache
                .entries
                .keys()
                .map(|key| key.field.scope)
                .filter(matches_app)
            {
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

    /// Effective `representation && semantic_graph` (ADR-0037 §4.3).
    pub fn semantic_graph_enabled(&self) -> bool {
        self.shared.enabled && self.shared.semantic_graph
    }

    /// Effective `representation && semantic_graph && map_surface` (reserved content map).
    pub fn map_surface_enabled(&self) -> bool {
        self.shared.enabled && self.shared.map_surface
    }

    /// Effective `representation && semantic_graph && semantic_alternative` (active in 0.7c).
    pub fn semantic_alternative_enabled(&self) -> bool {
        self.shared.enabled && self.shared.semantic_graph && self.shared.semantic_alternative
    }

    /// Effective Related v2 (`related && semantic_graph_effective`).
    pub fn related_v2_enabled(&self) -> bool {
        self.shared.enabled && self.shared.related && self.shared.semantic_graph
    }

    pub(crate) fn content_active(&self) -> bool {
        self.shared.enabled && self.shared.semantic_graph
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

    /// Whether `experimental.learned_weights` is configured on an active content backend.
    #[must_use]
    pub fn learned_requested(&self) -> bool {
        self.shared.enabled && self.shared.semantic_graph && self.shared.learned_weights
    }

    /// Effective learned mode: requested (or an explicit test-pack install) and a verified pack
    /// is installed (`learned.v1`).
    #[must_use]
    pub fn learned_active(&self) -> bool {
        self.shared.enabled
            && self.shared.semantic_graph
            && (self.shared.learned_weights || self.shared.learned_install_allowed)
            && self.shared.learned.load().is_some()
    }

    /// Effective `semantic_graph && learned_weights && verified pack loaded` (ADR-0039 §7).
    #[must_use]
    pub fn learned_weights_effective(&self) -> bool {
        self.learned_active()
    }

    /// Installed learned operator bundle, if any.
    #[must_use]
    pub fn learned_operators(&self) -> Option<Arc<LearnedOperators>> {
        self.shared.learned.load_full()
    }

    /// Metadata-only summary of the installed verified weights pack.
    #[must_use]
    pub fn learned_pack_summary(&self) -> Option<PackSummary> {
        self.learned_operators().map(|ops| ops.summary())
    }

    /// Whether a verified weights pack is loaded and effective (`weights_loaded`).
    #[must_use]
    pub fn weights_loaded(&self) -> bool {
        self.learned_active()
    }

    /// Installed pack id, if effective (metadata only).
    #[must_use]
    pub fn weights_id(&self) -> Option<String> {
        self.learned_active()
            .then(|| self.learned_pack_summary())
            .flatten()
            .map(|summary| summary.header.pack_id)
    }

    /// Installed pack version, if effective (metadata only).
    #[must_use]
    pub fn weights_version(&self) -> Option<String> {
        self.learned_active()
            .then(|| self.learned_pack_summary())
            .flatten()
            .map(|summary| summary.header.pack_version)
    }

    /// Validate, verify and install one `gorca.weights.v1` pack from bytes (RAM only). Any
    /// failure clears the active learned bundle, increments the failure/fallback counters and
    /// leaves the runtime on the closed-form hashed baseline.
    ///
    /// # Errors
    /// Any codec, checksum, version, layout, licence or operator validation failure.
    pub fn install_learned_pack(&self, bytes: &[u8]) -> Result<PackSummary, WeightsError> {
        let packed =
            WeightPack::parse(bytes).and_then(|pack| LearnedOperators::from_pack(Arc::new(pack)));
        match packed {
            Ok(ops) => {
                let ops = Arc::new(ops);
                let summary = ops.summary();
                self.shared.learned.store(Some(ops));
                self.clear();
                Ok(summary)
            }
            Err(err) => {
                self.shared.learned.store(None);
                let c = &self.shared.counters;
                c.learned_pack_failures.fetch_add(1, Ordering::Relaxed);
                c.learned_fallbacks.fetch_add(1, Ordering::Relaxed);
                self.clear();
                Err(err)
            }
        }
    }

    /// Record a missing/unreadable configured pack and stay on the closed-form baseline.
    pub fn note_learned_pack_failure(&self) {
        self.shared.learned.store(None);
        let c = &self.shared.counters;
        c.learned_pack_failures.fetch_add(1, Ordering::Relaxed);
        c.learned_fallbacks.fetch_add(1, Ordering::Relaxed);
        self.clear();
    }

    fn note_learned_fallback(&self) {
        if self.learned_requested() && !self.learned_active() {
            self.shared
                .counters
                .learned_fallbacks
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn content_index_version(&self) -> &'static str {
        if let Some(ops) = self
            .learned_active()
            .then(|| self.learned_operators())
            .flatten()
        {
            if ops.is_v2() {
                CONTENT_INDEX_VERSION_LEARNED_V2
            } else {
                CONTENT_INDEX_VERSION_LEARNED
            }
        } else {
            CONTENT_INDEX_VERSION
        }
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

    /// Test hook: record that a detached blocking closure observed its cancel flag.
    #[cfg(test)]
    pub(crate) fn note_test_blocking_cancelled(&self) {
        self.shared
            .test_blocking_cancelled
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Test hook: number of detached blocking closures that observed cancellation.
    #[cfg(test)]
    pub(crate) fn test_blocking_cancelled(&self) -> u64 {
        self.shared.test_blocking_cancelled.load(Ordering::Relaxed)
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
                if let Some(pending) = &mut entry.pending {
                    pending.deadline = past;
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

    /// Record that safe mode withheld a configured content backend (ADR-0037 §4.4).
    pub fn note_content_safe_off(&self) {
        self.shared
            .counters
            .content_safe_off
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Diagnostics lines for `gorca ctl status` and `counters.toml [extra]`: counts and bytes
    /// only, never content, keys or vectors (ADR-0036 §4.4).
    #[must_use]
    pub fn counters_extra(&self) -> String {
        let c = self.counters().snapshot();
        let mut out = format!(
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
        );
        if self.shared.semantic_graph || c.content_safe_off > 0 {
            use std::fmt::Write as _;
            let _ = write!(
                out,
                "repr_views_text_entries = {}\nrepr_views_text_bytes = {}\nrepr_views_struct_entries = {}\nrepr_views_struct_bytes = {}\nrepr_views_layout_entries = {}\nrepr_views_layout_bytes = {}\nrepr_views_code_entries = {}\nrepr_views_code_bytes = {}\nrepr_content_builds = {}\nrepr_content_queries = {}\nrepr_content_failures = {}\nrepr_enrich_queries = {}\nrepr_enrich_inferred = {}\nrepr_graph_edges = {}\nrepr_semantic_alt_queries = {}\nrepr_semantic_alt_hits = {}\nrepr_content_evictions = {}\nrepr_content_safe_off = {}\n",
                c.views_text_entries,
                c.views_text_bytes,
                c.views_struct_entries,
                c.views_struct_bytes,
                c.views_layout_entries,
                c.views_layout_bytes,
                c.views_code_entries,
                c.views_code_bytes,
                c.content_builds,
                c.content_queries,
                c.content_failures,
                c.enrich_queries,
                c.enrich_inferred,
                c.graph_edges,
                c.semantic_alt_queries,
                c.semantic_alt_hits,
                c.content_evictions,
                c.content_safe_off,
            );
        }
        let learned_requested =
            (self.shared.learned_weights || self.learned_active()) && self.shared.semantic_graph;
        let learned = self.shared.learned.load();
        if learned_requested
            || c.learned_pack_failures > 0
            || c.learned_queries > 0
            || c.learned_fallbacks > 0
        {
            use std::fmt::Write as _;
            let diag_token = |value: &str| -> String {
                if value.is_empty() {
                    return "-".to_owned();
                }
                value
                    .chars()
                    .take(128)
                    .map(|ch| {
                        if ch.is_control() || ch.is_whitespace() {
                            '_'
                        } else {
                            ch
                        }
                    })
                    .collect()
            };
            let (bytes, id, version, sha) = learned.as_ref().map_or_else(
                || (0usize, "-".to_owned(), "-".to_owned(), "-".to_owned()),
                |ops| {
                    let summary = ops.summary();
                    (
                        summary.bytes,
                        diag_token(&summary.header.pack_id),
                        diag_token(&summary.header.pack_version),
                        summary.sha256,
                    )
                },
            );
            let _ = write!(
                out,
                "repr_learned_pack_failures = {}\nrepr_learned_queries = {}\nrepr_learned_fallbacks = {}\nrepr_weights_loaded = {}\nrepr_weights_bytes = {}\nrepr_weights_id = {}\nrepr_weights_version = {}\nrepr_weights_sha256 = {}\n",
                c.learned_pack_failures,
                c.learned_queries,
                c.learned_fallbacks,
                u8::from(learned.is_some()),
                bytes,
                id,
                version,
                diag_token(&sha),
            );
        }
        out
    }

    /// Queue one stale-while-rebuild job for a Ready entry whose source revision moved on.
    /// The pending slot is reserved under the cache lock so concurrent lookups coalesce onto
    /// one job; the Ready field stays visible until the worker replies.
    fn schedule_field_refresh(&self, source: &ScopeSource, key: &FieldKey, now: Instant) -> bool {
        let Some((job, deadline)) = (|| {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = cache.entries.get_mut(&key.scope)?;
            if !entry.key.compatible(key)
                || !matches!(entry.state, FieldState::Ready { .. })
                || entry.key.revision == key.revision
                || entry.pending.is_some()
            {
                return None;
            }
            let job = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
            let deadline = now + self.shared.deadline;
            entry.pending = Some(PendingField { job, deadline });
            Some((job, deadline))
        })() else {
            return false;
        };
        let Some(tx) = self.sender() else {
            self.clear_pending_job(key.scope, job);
            return false;
        };
        let request = ReprRequest {
            job,
            key: *key,
            source: source.clone(),
            kind: ReprRequestKind::Field,
            deadline,
        };
        if tx.try_send(request).is_err() {
            self.clear_pending_job(key.scope, job);
            return false;
        }
        self.shared
            .counters
            .field_builds
            .fetch_add(1, Ordering::Relaxed);
        true
    }

    fn clear_pending_job(&self, scope: GraphScope, job: u64) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.entries.get_mut(&scope)
            && entry.pending.is_some_and(|pending| pending.job == job)
        {
            entry.pending = None;
        }
    }

    /// Look up a cached field without changing hit/miss counters or LRU order (chooser
    /// counts/pages). Never requests work: a stale Ready field schedules nothing here, so a
    /// chooser timer retry cannot restart a rebuild loop.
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

    /// Peek a warm field like [`Self::peek`] and, when it is a stale Ready field (the live
    /// source revision moved on), queue one coalesced background rebuild. A chooser source calls
    /// this once when it opens: the stale field is served meanwhile, and once the pending
    /// refresh expires or fails nothing schedules another one until the next explicit open.
    pub fn peek_refresh(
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
        if matches!(found, CacheLookup::Ready(_)) {
            let _ = self.schedule_field_refresh(source, &key, now);
        }
        found
    }

    /// Look up a warm field for the given source and current vectors. A stale Ready field is
    /// returned immediately while a coalesced background rebuild is queued.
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
        let (found, expired) = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lookup(&key, now);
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
                let _ = self.schedule_field_refresh(source, &key, now);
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

    /// Look up a warm field or request a cold build. Returns `Ready` when warm (including a
    /// stale Ready field while a background rebuild is queued), `Pending` after queueing a
    /// cold build, `Failed` when the worker cannot accept the request.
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
        let found = {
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
            found
        };
        match found {
            CacheLookup::Ready(f) => {
                self.shared
                    .counters
                    .field_hits
                    .fetch_add(1, Ordering::Relaxed);
                let _ = self.schedule_field_refresh(&source, &key, now);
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
                        pending: None,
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
        if self.shared.semantic_graph {
            match self
                .learned_active()
                .then(|| self.learned_operators())
                .flatten()
            {
                Some(ops) if ops.is_v2() => RelatedKey::for_content_learned_v2(&field_key),
                Some(_) => RelatedKey::for_content_learned(&field_key),
                None => RelatedKey::for_content(&field_key),
            }
        } else {
            RelatedKey::from_field(&field_key)
        }
    }

    /// Cache key of the content index for a source/epoch/availability/context (map worker).
    pub(crate) fn content_key(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: Availability,
        context: Context,
    ) -> RelatedKey {
        self.related_key(source, epoch, availability, context)
    }

    fn related_key_for_field(&self, field_key: &FieldKey) -> RelatedKey {
        if self.shared.semantic_graph {
            match self
                .learned_active()
                .then(|| self.learned_operators())
                .flatten()
            {
                Some(ops) if ops.is_v2() => RelatedKey::for_content_learned_v2(field_key),
                Some(_) => RelatedKey::for_content_learned(field_key),
                None => RelatedKey::for_content(field_key),
            }
        } else {
            RelatedKey::from_field(field_key)
        }
    }

    #[allow(clippy::trivially_copy_pass_by_ref)]
    fn semantic_alt_key(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        node: u32,
    ) -> SemanticAltKey {
        let field = FieldKey::new(
            source.scope(),
            source.revision(),
            epoch,
            availability,
            context,
            &self.shared.params,
        );
        SemanticAltKey {
            field,
            node,
            params_version: SEMANTIC_ALT_VERSION,
            content_version: self.content_index_version(),
        }
    }

    fn refresh_vector_gauges(&self, cache: &RelatedCache) {
        let mut entries = 0u64;
        let mut bytes = 0u64;
        let mut views = [[0u64; 2]; 4];
        for entry in cache.entries.values() {
            if let RelatedState::Ready { index, .. } = &entry.state {
                entries = entries
                    .saturating_add(u64::try_from(index.vector_entries()).unwrap_or(u64::MAX));
                bytes =
                    bytes.saturating_add(u64::try_from(index.store_bytes()).unwrap_or(u64::MAX));
                if index.is_content() {
                    for (slot, acc) in views.iter_mut().enumerate() {
                        let (e, b) = index.view_stats(slot);
                        acc[0] = acc[0].saturating_add(e);
                        acc[1] = acc[1].saturating_add(b);
                    }
                }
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
        let c = &self.shared.counters;
        c.views_text_entries.store(views[0][0], Ordering::Relaxed);
        c.views_text_bytes.store(views[0][1], Ordering::Relaxed);
        c.views_struct_entries.store(views[1][0], Ordering::Relaxed);
        c.views_struct_bytes.store(views[1][1], Ordering::Relaxed);
        c.views_layout_entries.store(views[2][0], Ordering::Relaxed);
        c.views_layout_bytes.store(views[2][1], Ordering::Relaxed);
        c.views_code_entries.store(views[3][0], Ordering::Relaxed);
        c.views_code_bytes.store(views[3][1], Ordering::Relaxed);
    }

    /// Test-only: install a ready related index directly in the cache.
    #[cfg(test)]
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(crate) fn test_install_related(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        index: Arc<RelatedIndex>,
    ) {
        let field_key = FieldKey::new(
            source.scope(),
            source.revision(),
            epoch,
            availability,
            context,
            &self.shared.params,
        );
        let key = self.related_key_for_field(&field_key);
        let mut cache = self
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.entries.insert(
            source.scope(),
            RelatedEntry {
                key,
                field_key,
                state: RelatedState::Ready {
                    rev: field_key.revision,
                    index,
                },
                tick: 0,
                query: None,
            },
        );
        cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
    }

    /// Peek a warm related index without touching counters or LRU order.
    pub fn related_peek(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
    ) -> RelatedLookup {
        if !self.shared.enabled || !(self.shared.related || self.shared.semantic_graph) {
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
        if !self.shared.enabled || !(self.shared.related || self.shared.semantic_graph) {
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
        if !self.shared.enabled || !(self.shared.related || self.shared.semantic_graph) {
            return RelatedLookup::Disabled;
        }
        if self.shared.session_key.is_none() {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return RelatedLookup::Failed(ReprError::Unavailable);
        }
        if self.shared.semantic_graph && self.learned_requested() && !self.learned_active() {
            self.note_learned_fallback();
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
        let key = self.related_key_for_field(&field_key);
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
        // Reserve the store budget capped by the remaining cache headroom after other scopes,
        // so a pending build neither claims the full 96 MiB beside warm indexes nor lets two
        // concurrent builds account above RELATED_CACHE_BUDGET. The same reservation caps the
        // learned projection cache allocated by this build before it becomes Ready.
        let other_bytes = cache
            .entries
            .iter()
            .filter(|(entry_scope, _)| **entry_scope != scope)
            .map(|(_, entry)| match &entry.state {
                RelatedState::Ready { index, .. } => index.bytes(),
                RelatedState::Building { reserved_bytes, .. } => *reserved_bytes,
                RelatedState::Off | RelatedState::Absent | RelatedState::Failed { .. } => 0,
            })
            .fold(0usize, usize::saturating_add);
        let headroom = RELATED_CACHE_BUDGET.saturating_sub(other_bytes);
        let reserved_bytes = self
            .shared
            .related_store_budget
            .load(Ordering::Relaxed)
            .min(headroom);
        let job = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
        let deadline = now + RELATED_BUILD_DEADLINE;
        let request = ReprRequest {
            job,
            key: field_key,
            source,
            kind: ReprRequestKind::RelatedBuild {
                current,
                budget_bytes: reserved_bytes,
            },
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
        let (_, content_evicted) = cache.evict_to_budget(RELATED_CACHE_BUDGET, None);
        if content_evicted > 0 {
            self.shared.counters.content_evictions.fetch_add(
                u64::try_from(content_evicted).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        self.refresh_vector_gauges(&cache);
        self.shared
            .counters
            .related_builds
            .fetch_add(1, Ordering::Relaxed);
        if self.content_active() {
            self.shared
                .counters
                .content_builds
                .fetch_add(1, Ordering::Relaxed);
        }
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
        if !self.shared.enabled || !(self.shared.related || self.shared.semantic_graph) {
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
        if !self.shared.enabled || !(self.shared.related || self.shared.semantic_graph) {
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
        if self.content_active() {
            self.shared
                .counters
                .content_queries
                .fetch_add(1, Ordering::Relaxed);
        }
        RelatedQueryLookup::Pending
    }

    /// Look up a cached semantic-alternative result without requesting work.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn semantic_alt_lookup(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        node: u32,
    ) -> SemanticAltLookup {
        if !self.semantic_alternative_enabled() {
            return SemanticAltLookup::Disabled;
        }
        let key = self.semantic_alt_key(source, epoch, availability, context, node);
        let now = Instant::now();
        let (found, expired) = self
            .shared
            .semantic_alt_cache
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

    /// Look up a cached semantic-alternative result or queue one 250 ms worker job.
    #[allow(clippy::too_many_arguments, clippy::trivially_copy_pass_by_ref)]
    pub fn semantic_alt_or_request(
        &self,
        source: &ScopeSource,
        epoch: Epoch,
        availability: &Availability,
        context: &Context,
        field: Arc<ScopeField>,
        index: Option<Arc<RelatedIndex>>,
        field_node: u32,
        related_node: Option<u32>,
    ) -> SemanticAltLookup {
        if !self.semantic_alternative_enabled() {
            return SemanticAltLookup::Disabled;
        }
        self.note_learned_fallback();
        let key = self.semantic_alt_key(source, epoch, availability, context, field_node);
        let now = Instant::now();
        let mut cache = self
            .shared
            .semantic_alt_cache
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
            SemanticAltLookup::Ready(alt) => return SemanticAltLookup::Ready(alt),
            SemanticAltLookup::Pending => return SemanticAltLookup::Pending,
            SemanticAltLookup::Failed(_)
            | SemanticAltLookup::Missing
            | SemanticAltLookup::Disabled => {}
        }
        let Some(tx) = self.sender() else {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return SemanticAltLookup::Failed(ReprError::Unavailable);
        };
        let job = self.shared.next_job.fetch_add(1, Ordering::Relaxed);
        let deadline = now + SEMANTIC_ALT_DEADLINE;
        let request = ReprRequest {
            job,
            key: key.field,
            source: source.clone(),
            kind: ReprRequestKind::SemanticAlternative {
                field,
                index,
                field_node,
                related_node,
            },
            deadline,
        };
        if tx.try_send(request).is_err() {
            self.shared
                .counters
                .related_failures
                .fetch_add(1, Ordering::Relaxed);
            return SemanticAltLookup::Failed(ReprError::Unavailable);
        }
        cache.insert_pending(key, job, deadline);
        cache.evict_to_budget(CONTENT_OVERLAY_BUDGET, Some(key));
        SemanticAltLookup::Pending
    }

    /// Logical bytes charged to the semantic-alternative side cache (bounded by
    /// [`CONTENT_OVERLAY_BUDGET`]).
    #[must_use]
    pub fn semantic_alt_cache_bytes(&self) -> usize {
        self.shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
    }

    /// Number of semantic-alternative side-cache entries (Ready, Pending and Failed).
    #[must_use]
    pub fn semantic_alt_cache_entries(&self) -> usize {
        self.shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    fn complete_semantic_alt(&self, reply: &ReprReply) -> bool {
        let (job, key_field, node, alt, err) = match reply {
            ReprReply::SemanticAltDone {
                job,
                key,
                node,
                alt,
            } => (*job, *key, *node, Some(*alt), None),
            ReprReply::SemanticAltFailed {
                job,
                key,
                node,
                err,
            } => (*job, *key, *node, None, Some(*err)),
            ReprReply::Built { .. }
            | ReprReply::Failed { .. }
            | ReprReply::RelatedBuilt { .. }
            | ReprReply::RelatedQueried { .. }
            | ReprReply::RelatedBuildFailed { .. }
            | ReprReply::RelatedQueryFailed { .. } => return false,
        };
        let key = SemanticAltKey {
            field: key_field,
            node,
            params_version: SEMANTIC_ALT_VERSION,
            content_version: self.content_index_version(),
        };
        let mut cache = self
            .shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let accepted = if let Some(entry) = cache.entries.get_mut(&key) {
            if matches!(entry.state, SemanticAltState::Pending { job: j, .. } if j == job) {
                match (alt, err) {
                    (Some(found), _) => {
                        entry.state = SemanticAltState::Ready(found);
                        self.shared
                            .counters
                            .semantic_alt_queries
                            .fetch_add(1, Ordering::Relaxed);
                        if found.is_some() {
                            self.shared
                                .counters
                                .semantic_alt_hits
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    (None, Some(err)) => {
                        entry.state = SemanticAltState::Failed {
                            err,
                            at: Instant::now(),
                        };
                        self.shared
                            .counters
                            .related_failures
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    (None, None) => return false,
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if accepted {
            let tick = cache.tick.saturating_add(1);
            cache.tick = tick;
            if let Some(entry) = cache.entries.get_mut(&key) {
                entry.tick = tick;
            }
            cache.bytes = cache.recompute_bytes();
            cache.evict_to_budget(CONTENT_OVERLAY_BUDGET, Some(key));
        }
        accepted
    }

    /// Transition every expired Building/query entry to a typed timeout failure; a stale
    /// pending field refresh is cleared and reported separately (a Ready field stays served).
    /// Called by the Reader timer (R-7) and lazily by lookups.
    pub fn expire_deadlines(&self, now: Instant) -> ExpiredDeadlines {
        let mut expired = ExpiredDeadlines::default();
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (fatal, pending) = cache.expire_due(now);
            if fatal > 0 {
                self.shared
                    .counters
                    .field_failures
                    .fetch_add(u64::try_from(fatal).unwrap_or(u64::MAX), Ordering::Relaxed);
                expired.fatal = expired.fatal.saturating_add(fatal);
            }
            expired.pending = expired.pending.saturating_add(pending);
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
                expired.fatal = expired.fatal.saturating_add(n);
            }
        }
        {
            let mut cache = self
                .shared
                .semantic_alt_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let n = cache.expire_due(now);
            cache.evict_to_budget(CONTENT_OVERLAY_BUDGET, None);
            if n > 0 {
                self.shared
                    .counters
                    .related_failures
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
                expired.fatal = expired.fatal.saturating_add(n);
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
        let semantic = self
            .shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_deadline();
        [field, related, semantic].into_iter().flatten().min()
    }

    fn complete_related(&self, reply: &ReprReply) -> bool {
        let field_key = reply.key();
        let rkey = self.related_key_for_field(&field_key);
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
                if let Some((_, ranking)) = query {
                    let learned = matches!(
                        ranking.params_version,
                        LEARNED_RANK_VERSION | gorca_content::LEARNED_RANK_VERSION_V2
                    );
                    let v2 = ranking.params_version == gorca_content::RELATED_V2_VERSION;
                    if learned {
                        self.shared
                            .counters
                            .learned_queries
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if index.is_content() && (v2 || learned) {
                        self.shared
                            .counters
                            .enrich_queries
                            .fetch_add(1, Ordering::Relaxed);
                        if ranking.inferred_mask != 0 {
                            self.shared
                                .counters
                                .enrich_inferred
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                cache.bytes = RelatedCache::recompute_bytes(&cache.entries);
                let (_, content_evicted) = cache.evict_to_budget(RELATED_CACHE_BUDGET, None);
                if content_evicted > 0 {
                    self.shared.counters.content_evictions.fetch_add(
                        u64::try_from(content_evicted).unwrap_or(u64::MAX),
                        Ordering::Relaxed,
                    );
                }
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
                let learned = matches!(
                    ranking.params_version,
                    LEARNED_RANK_VERSION | gorca_content::LEARNED_RANK_VERSION_V2
                );
                let v2 = ranking.params_version == gorca_content::RELATED_V2_VERSION;
                if learned {
                    self.shared
                        .counters
                        .learned_queries
                        .fetch_add(1, Ordering::Relaxed);
                }
                if v2 || learned {
                    self.shared
                        .counters
                        .enrich_queries
                        .fetch_add(1, Ordering::Relaxed);
                    if ranking.inferred_mask != 0 {
                        self.shared
                            .counters
                            .enrich_inferred
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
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
                if self.shared.semantic_graph {
                    self.shared
                        .counters
                        .content_failures
                        .fetch_add(1, Ordering::Relaxed);
                }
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
                if self.shared.semantic_graph {
                    self.shared
                        .counters
                        .content_failures
                        .fetch_add(1, Ordering::Relaxed);
                }
                true
            }
            ReprReply::Built { .. }
            | ReprReply::Failed { .. }
            | ReprReply::SemanticAltDone { .. }
            | ReprReply::SemanticAltFailed { .. } => false,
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
        if reply.is_semantic_alt() {
            return self.complete_semantic_alt(reply);
        }
        {
            let mut cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let outcome = cache.finish(reply);
            match outcome {
                FieldFinish::Stale => {
                    self.shared
                        .counters
                        .field_stale_drops
                        .fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                FieldFinish::KeptReady => {
                    self.shared
                        .counters
                        .field_failures
                        .fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                FieldFinish::Built | FieldFinish::Failed => {
                    cache.bytes = FieldCache::recompute_bytes(&cache.entries);
                }
            }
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
                | ReprReply::RelatedQueryFailed { .. }
                | ReprReply::SemanticAltDone { .. }
                | ReprReply::SemanticAltFailed { .. } => return false,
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
                pending: None,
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
            .lookup_exact(key, Instant::now())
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

    /// Register the supervisor's currently running job cancel flag for revocation.
    pub(crate) fn begin_active_job(&self, job: u64, scope: GraphScope, cancel: Arc<AtomicBool>) {
        *self
            .shared
            .active_job
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(ActiveJob { job, scope, cancel });
    }

    /// Clear the active-job registration after the supervisor finishes/aborts the job.
    pub(crate) fn finish_active_job(&self, job: u64) {
        let mut active = self
            .shared
            .active_job
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if active.as_ref().is_some_and(|active| active.job == job) {
            *active = None;
        }
    }

    fn cancel_active_scope(&self, scope: GraphScope) {
        if let Some(active) = self
            .shared
            .active_job
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            && active.scope == scope
        {
            active.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn cancel_active_all(&self) {
        if let Some(active) = self
            .shared
            .active_job
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            active.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Whether a queued/active request belongs to a revoked epoch/scope entry.
    pub(crate) fn request_is_revoked(&self, req: &ReprRequest) -> bool {
        if req.key.epoch != self.epoch() {
            return true;
        }
        if !self.shared.has_revocation.load(Ordering::Relaxed) {
            return false;
        }
        let scope = req.key.scope;
        match req.kind {
            ReprRequestKind::Field => {
                let cache = self
                    .shared
                    .cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                !cache.entries.get(&scope).is_some_and(|entry| {
                    matches!(entry.state, FieldState::Building { job, .. } if job == req.job)
                        || entry.pending.is_some_and(|pending| pending.job == req.job)
                })
            }
            ReprRequestKind::RelatedBuild { .. } => {
                let cache = self
                    .shared
                    .related_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                !cache.entries.get(&scope).is_some_and(|entry| {
                    matches!(entry.state, RelatedState::Building { job, .. } if job == req.job)
                })
            }
            ReprRequestKind::RelatedQuery { current, .. } => {
                let cache = self
                    .shared
                    .related_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                !cache.entries.get(&scope).is_some_and(|entry| {
                    entry.query.as_ref().is_some_and(|query| {
                        query.node == current
                            && matches!(query.state, QueryState::Pending { job, .. } if job == req.job)
                    })
                })
            }
            ReprRequestKind::SemanticAlternative { field_node, .. } => {
                let cache = self
                    .shared
                    .semantic_alt_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                !cache.entries.iter().any(|(key, entry)| {
                    key.field == req.key
                        && key.node == field_node
                        && matches!(entry.state, SemanticAltState::Pending { job, .. } if job == req.job)
                })
            }
        }
    }

    /// Whether the currently running job was revoked by epoch bump/scope drop.
    pub(crate) fn active_job_revoked(&self, job: u64, key: &FieldKey) -> bool {
        if key.epoch != self.epoch() {
            return true;
        }
        let scope = key.scope;
        let field_active = {
            let cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.entries.get(&scope).is_some_and(|entry| {
                matches!(entry.state, FieldState::Building { job: j, .. } if j == job)
                    || entry.pending.is_some_and(|pending| pending.job == job)
            })
        };
        if field_active {
            return false;
        }
        let related_active = {
            let cache = self
                .shared
                .related_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.entries.get(&scope).is_some_and(|entry| {
                matches!(entry.state, RelatedState::Building { job: j, .. } if j == job)
                    || entry.query.as_ref().is_some_and(|query| {
                        matches!(query.state, QueryState::Pending { job: j, .. } if j == job)
                    })
            })
        };
        if related_active {
            return false;
        }
        let semantic_active = {
            let cache = self
                .shared
                .semantic_alt_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.entries.values().any(
                |entry| matches!(entry.state, SemanticAltState::Pending { job: j, .. } if j == job),
            )
        };
        !semantic_active
    }

    /// Future resolved when a revocation notification arrives.
    pub(crate) async fn revocation_notified(&self) {
        self.shared.revocation_notify.notified().await;
    }

    /// Drop a scope's cached/building field and related index (scope close, app Gone, doc
    /// closed, revocation).
    pub fn drop_scope(&self, scope: GraphScope) {
        self.cancel_active_scope(scope);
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
        self.shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_scope(scope);
        self.refresh_vector_gauges(&rel);
        self.shared.has_revocation.store(true, Ordering::Relaxed);
        self.shared.revocation_notify.notify_one();
    }

    /// Drop every cached field, related index and query (privacy epoch bump, masking, config
    /// reload). Dropped related indexes are counted as revocations.
    pub fn clear(&self) {
        self.cancel_active_all();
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
        self.shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.refresh_vector_gauges(&rel);
        self.shared.has_revocation.store(true, Ordering::Relaxed);
        self.shared.revocation_notify.notify_one();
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
        {
            let n = self
                .shared
                .semantic_alt_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .fail_in_flight(err);
            if n > 0 {
                self.shared
                    .counters
                    .related_failures
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
            }
            failed = failed.saturating_add(n);
        }
        self.cancel_active_all();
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
