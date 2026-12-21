// SPDX-License-Identifier: GPL-3.0-or-later
//! The fact-source runtime (M23-0, ADR-0024 section 2.6): source registry, scope router,
//! `FactPort` handling, admission in bounded slices, TTL wheel, parking, quarantine and
//! O(1)-issue revocation.
//!
//! The runtime is deterministic: callers pass the logical time in milliseconds and drain the
//! events the runtime produces (`RuntimeEvent`) into their writers. A writer applies an epoch
//! event to `FUSE` in the same turn (synchronous focus-chain re-fuse), so a revoked or
//! quarantined source is silent immediately. No call blocks on IO or another actor; `pump`
//! stops at the 50 us slice budget and the caller checks its interactive lane between slices.

use std::collections::{BTreeMap, BinaryHeap, VecDeque};

use crate::hash::FastMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gorca_model::fact::{Basis, Confidence, Fact, FactValue, SourceId, SrcSeq, Subject};
use gorca_model::sem::{GroupCode, SourceClass};
use gorca_rt::CancellationToken;

use crate::admit::{
    Admission, Admitted, BindInfo, PrivacyClass, RejectReason, Scope, ScopeLookup, ScopeView,
    Severity, admit, truncate_page_strings,
};
use crate::descriptor::{SourceDescriptor, StableIdentity};
use crate::epoch::{EpochBook, MaskKind, MaskMessage, SourceEpoch};
use crate::grant::SourceGrant;
use crate::metrics::{Diagnostics, SourceHealth, SourceMetrics};
use crate::policy::grant_is_within_policy;
use crate::port::{FactPort, OfferOutcome, PortSignals, PortStats};
use crate::router::{DefaultRouter, ScopeRouter, WriterKey};
use crate::source::SourceCtl;
use crate::state::{IdentityKey, Notice, SourceBook, SourceEffect, SourceEvent, SourceState};
use crate::ttl::{TimerWheel, TtlPolicy};

/// Default quiet window before a throttled (source, scope) returns to `Active` (10 s).
pub const QUIET_MS: u64 = 10_000;
/// Default grace before a detached source's registers are purged (30 s).
pub const DETACH_MS: u64 = 30_000;
/// TTL of a parked (unbound) fact (ADR-0024 section 2.3.2: 5 s).
pub const PARKED_TTL_MS: u64 = 5_000;
/// Maximum admission slice (ADR-0024 section 2.6: 50 us).
pub const MAX_SLICE_MICROS: u32 = 50;
/// Maximum wall time one `pump_round` may take before returning with `more` set.
pub const MAX_ROUND_MICROS: u32 = 1_000;

/// Runtime configuration (defaults are the ADR-0024 values).
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub quiet_ms: u64,
    pub detach_ms: u64,
    pub parked_ttl_ms: u64,
    pub ttl_policy: TtlPolicy,
    pub slice_micros: u32,
    pub max_sources: usize,
    pub max_scopes: usize,
    pub slot_base: u32,
    /// Entries released per `tick` by the background maintenance pass.
    pub maintenance_entries: usize,
}

impl Default for RuntimeConfig {
    fn default() -> RuntimeConfig {
        RuntimeConfig {
            quiet_ms: QUIET_MS,
            detach_ms: DETACH_MS,
            parked_ttl_ms: PARKED_TTL_MS,
            ttl_policy: TtlPolicy::default(),
            slice_micros: MAX_SLICE_MICROS,
            max_sources: 1024,
            max_scopes: 4096,
            // Above the ranges used by the core's fixed sources (layout label 0x4C42,
            // plugin sources 0x5000+).
            slot_base: 0x8000,
            maintenance_entries: 256,
        }
    }
}

/// Runtime errors (all caller errors; a hostile source never triggers one of these).
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RuntimeError {
    #[error("only non-primary sources register with the runtime")]
    PrimaryNotSupported,
    #[error("the source registry is full")]
    TooManySources,
    #[error("the scope limit is full")]
    TooManyScopes,
    #[error("source slot space is exhausted")]
    SlotExhausted,
    #[error("unknown source")]
    UnknownSource,
    #[error("scope is not attached")]
    NotAttached,
    #[error("the grant class does not match the source descriptor")]
    ClassMismatch,
    #[error("the grant tier does not match the verified source identity")]
    TierMismatch,
    #[error("the grant exceeds the policy limits for its class and tier")]
    GrantOutOfPolicy,
}

/// A writer-facing event produced by the runtime. Epoch events carry the timeline message the
/// writer passes to `Epochs::join_source`; `refocus` asks for the synchronous focus-chain and
/// visible-window re-fuse of the same turn (FS-7, M-10).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeEvent {
    Epoch {
        message: MaskMessage,
        state: SourceState,
        refocus: bool,
        purge: bool,
    },
    Notice {
        source: SourceId,
        scope: Scope,
        notice: Notice,
    },
    Admitted {
        source: SourceId,
        scope: Scope,
        admitted: Box<Admitted>,
    },
    Expired {
        source: SourceId,
        scope: Scope,
        subject: Subject,
        group: GroupCode,
    },
    Released {
        source: SourceId,
        scope: Scope,
        epoch: SourceEpoch,
    },
}

/// Admission slice budget. `max_micros` is capped by [`RuntimeConfig::slice_micros`] (50 us).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SliceBudget {
    pub max_micros: u32,
    pub max_facts: u32,
}

impl Default for SliceBudget {
    fn default() -> SliceBudget {
        SliceBudget {
            max_micros: MAX_SLICE_MICROS,
            max_facts: u32::MAX,
        }
    }
}

impl SliceBudget {
    pub const fn new(max_micros: u32, max_facts: u32) -> SliceBudget {
        SliceBudget {
            max_micros,
            max_facts,
        }
    }
}

/// Result of one admission slice.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SliceReport {
    pub processed: u32,
    pub admitted: u32,
    pub parked: u32,
    pub rejected: u32,
    pub superseded: u32,
    pub duplicates: u32,
    pub collisions: u32,
    pub dropped: u32,
    pub elapsed_micros: u64,
    pub more: bool,
}

impl SliceReport {
    pub fn merge(&mut self, other: SliceReport) {
        self.processed += other.processed;
        self.admitted += other.admitted;
        self.parked += other.parked;
        self.rejected += other.rejected;
        self.superseded += other.superseded;
        self.duplicates += other.duplicates;
        self.collisions += other.collisions;
        self.dropped += other.dropped;
        self.elapsed_micros = self.elapsed_micros.saturating_add(other.elapsed_micros);
        self.more = other.more;
    }
}

/// Background maintenance budget (entries released per call).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MaintenanceBudget {
    pub max_entries: usize,
}

impl Default for MaintenanceBudget {
    fn default() -> MaintenanceBudget {
        MaintenanceBudget { max_entries: 4096 }
    }
}

/// What `maintenance` released in bounded chunks.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintenanceReport {
    pub purged_entries: usize,
    pub port_entries: usize,
}

/// Result of a timer tick.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TickReport {
    pub timers_fired: u32,
    pub expired: u32,
    pub maintenance: MaintenanceReport,
}

/// Result of retrying the parked facts of one (source, scope).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RetryReport {
    pub retried: u32,
    pub admitted: u32,
    pub parked: u32,
    pub rejected: u32,
    pub dropped: u32,
}

#[derive(Clone, Debug)]
struct SourceEntry {
    descriptor: SourceDescriptor,
    identity: StableIdentity,
}

#[derive(Debug)]
struct Attachment {
    writer: WriterKey,
    /// Shared handle to this attachment's port, avoiding a ports-map lookup on every offer.
    port: FactPort,
    grant: SourceGrant,
    /// Compact handle to this attachment's stable identity in the session book, so the
    /// per-fact liveness check reads the book state in O(1) without hashing identity strings.
    identity_key: IdentityKey,
    last_coarse: Option<u8>,
    cancel: CancellationToken,
}

/// One admitted register. The duplicate/collision decision compares the canonical fact fields
/// stored here (never a hash), so two different facts can never be mistaken for a duplicate.
type RegKey = (Subject, GroupCode);

#[derive(Debug)]
struct RegMeta {
    seq: SrcSeq,
    value: FactValue,
    basis: Basis,
    conf: Confidence,
    ttl_ms: Option<u32>,
    ttl_deadline: Option<u64>,
    expires_sent: bool,
    /// Index of this key in `ScopeRegs::keys`, kept valid by swap-remove.
    slot: usize,
    /// Sequence of the latest tombstone push for this register (lazy heap validation).
    tombstone_seq: u64,
}

impl RegMeta {
    fn same_fact(&self, fact: &Fact) -> bool {
        self.value == fact.value
            && self.basis == fact.basis
            && self.conf == fact.conf
            && self.ttl_ms == fact.ttl_ms
    }
}

/// One admitted register update passed to [`ScopeRegs::store`].
#[derive(Copy, Clone)]
struct RegUpdate<'a> {
    seq: SrcSeq,
    fact: &'a Fact,
    ttl_ms: Option<u32>,
    deadline: Option<u64>,
    is_retract: bool,
    max_live: usize,
}

/// Apply a sequence to an existing register; the bool is true when an expired tombstone was
/// revived and the scope's live counter must be incremented.
fn apply_update(meta: &mut RegMeta, update: RegUpdate<'_>) -> (FactOutcome, bool) {
    match update.seq.cmp(&meta.seq) {
        std::cmp::Ordering::Greater => {
            meta.seq = update.seq;
            meta.value = update.fact.value.clone();
            meta.basis = update.fact.basis;
            meta.conf = update.fact.conf;
            meta.ttl_ms = update.ttl_ms;
            meta.ttl_deadline = update.deadline;
            let revived = meta.expires_sent;
            meta.expires_sent = false;
            (FactOutcome::Stored, revived)
        }
        std::cmp::Ordering::Equal => {
            if meta.same_fact(update.fact) {
                (FactOutcome::Duplicate, false)
            } else {
                (FactOutcome::Collision, false)
            }
        }
        std::cmp::Ordering::Less => (FactOutcome::Superseded, false),
    }
}

/// An expired tombstone ordered by `(ttl_deadline, expiry sequence)` for bounded trimming.
/// The comparison is reversed so `BinaryHeap` pops the earliest deadline first.
#[derive(Debug, Eq, PartialEq)]
struct TombEntry {
    deadline: u64,
    seq: u64,
    key: RegKey,
}

impl Ord for TombEntry {
    fn cmp(&self, other: &TombEntry) -> std::cmp::Ordering {
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for TombEntry {
    fn partial_cmp(&self, other: &TombEntry) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Default)]
struct ScopeRegs {
    map: FastMap<RegKey, RegMeta>,
    keys: Vec<RegKey>,
    /// Live (non-expired) registers, maintained incrementally (SF-R2-1).
    live: usize,
    /// Expired tombstones, deadline-ordered; stale entries are dropped lazily.
    tombstones: BinaryHeap<TombEntry>,
    tombstone_next: u64,
}

impl ScopeRegs {
    /// Physical entries (live plus tombstones); used by diagnostics and purge accounting.
    fn len(&self) -> usize {
        self.map.len()
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Registers that are still live; expired tombstones do not count against `max_registers`
    /// (SF-1). Tombstones are bounded separately by `trim_tombstones`.
    fn live_len(&self) -> usize {
        self.live
    }

    fn is_live(&self, key: &RegKey) -> bool {
        self.map.get(key).is_some_and(|meta| !meta.expires_sent)
    }

    fn iter(&self) -> impl Iterator<Item = (&RegKey, &RegMeta)> {
        self.map.iter()
    }

    fn remove(&mut self, key: &RegKey) -> bool {
        let Some(meta) = self.map.remove(key) else {
            return false;
        };
        let slot = meta.slot;
        self.keys.swap_remove(slot);
        if slot < self.keys.len() {
            let moved = &self.keys[slot];
            if let Some(entry) = self.map.get_mut(moved) {
                entry.slot = slot;
            }
        }
        if !meta.expires_sent {
            self.live = self.live.saturating_sub(1);
        }
        true
    }

    /// Drop the key at the end of `keys` (background purge): O(1) without fixing slots.
    fn pop_entry(&mut self) -> bool {
        let Some(key) = self.keys.pop() else {
            return false;
        };
        let Some(meta) = self.map.remove(&key) else {
            return false;
        };
        if !meta.expires_sent {
            self.live = self.live.saturating_sub(1);
        }
        true
    }

    /// Mark a live register expired at `deadline` and push its tombstone; O(log n).
    fn expire(&mut self, key: &RegKey, deadline: u64) -> bool {
        let Some(meta) = self.map.get_mut(key) else {
            return false;
        };
        if meta.expires_sent || meta.ttl_deadline != Some(deadline) {
            return false;
        }
        meta.expires_sent = true;
        self.tombstone_next = self.tombstone_next.wrapping_add(1);
        let seq = self.tombstone_next;
        meta.tombstone_seq = seq;
        self.live = self.live.saturating_sub(1);
        self.tombstones.push(TombEntry {
            deadline,
            seq,
            key: key.clone(),
        });
        true
    }

    /// Store one admitted register with a single map lookup: update an existing register (or
    /// revive an expired tombstone on a greater sequence) or insert a new live one and trim
    /// tombstones. Handles the retraction no-op rule for absent/expired registers.
    fn store(&mut self, key: RegKey, update: RegUpdate<'_>) -> FactOutcome {
        let updated = if let Some(meta) = self.map.get_mut(&key) {
            if update.is_retract && meta.expires_sent {
                return FactOutcome::RetractNoop;
            }
            Some(apply_update(meta, update))
        } else {
            None
        };
        if let Some((outcome, revived)) = updated {
            if revived {
                self.live += 1;
                // The revived register's tombstone heap entry is now stale; bound stale
                // entries after revive-only churn just like the new-key insert path.
                self.trim_tombstones(update.max_live);
            }
            return outcome;
        }
        if update.is_retract {
            return FactOutcome::RetractNoop;
        }
        let slot = self.keys.len();
        self.keys.push(key.clone());
        self.map.insert(
            key,
            RegMeta {
                seq: update.seq,
                value: update.fact.value.clone(),
                basis: update.fact.basis,
                conf: update.fact.conf,
                ttl_ms: update.ttl_ms,
                ttl_deadline: update.deadline,
                expires_sent: false,
                slot,
                tombstone_seq: 0,
            },
        );
        self.live += 1;
        self.trim_tombstones(update.max_live);
        FactOutcome::Stored
    }

    fn next_valid_tombstone(&mut self) -> Option<RegKey> {
        while let Some(entry) = self.tombstones.pop() {
            let valid = self
                .map
                .get(&entry.key)
                .is_some_and(|meta| meta.expires_sent && meta.tombstone_seq == entry.seq);
            if valid {
                return Some(entry.key);
            }
        }
        None
    }

    /// Keep at most `live_limit` expired tombstones (total `2 * live_limit` entries) so a
    /// long-lived dynamic scope cannot grow without bound while late sequences still see a
    /// recent tombstone. Each trim step is O(log n), not a full map scan.
    fn trim_tombstones(&mut self, live_limit: usize) {
        let limit = live_limit.saturating_mul(2);
        while self.map.len() > limit {
            let Some(victim) = self.next_valid_tombstone() else {
                break;
            };
            self.remove(&victim);
        }
        let valid_tombstones = self.map.len().saturating_sub(self.live);
        let heap_budget = valid_tombstones
            .saturating_mul(2)
            .saturating_add(64)
            .saturating_add(self.map.len() / 8);
        if self.tombstones.len() > heap_budget {
            self.tombstones.clear();
            for (key, meta) in &self.map {
                if meta.expires_sent {
                    self.tombstones.push(TombEntry {
                        deadline: meta.ttl_deadline.unwrap_or(u64::MAX),
                        seq: meta.tombstone_seq,
                        key: key.clone(),
                    });
                }
            }
        }
    }
}

#[derive(Debug)]
struct ParkedFact {
    fact: Fact,
    expires_at: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct ScopeTimers {
    quiet_due: Option<u64>,
    detach_due: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TimerKey {
    Quiet {
        source: SourceId,
        scope: Scope,
    },
    Detach {
        source: SourceId,
        scope: Scope,
    },
    Ttl {
        source: SourceId,
        scope: Scope,
        subject: Subject,
        group: GroupCode,
    },
    Parked {
        source: SourceId,
        scope: Scope,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingFact {
    source: SourceId,
    scope: Scope,
    fact: Fact,
}

#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
struct AccEffect {
    mask: bool,
    unmask: bool,
    purge: bool,
    refocus: bool,
    notices: Vec<Notice>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum FactOutcome {
    Stored,
    Superseded,
    Duplicate,
    Collision,
    RetractNoop,
    Parked,
    Rejected,
    Dropped,
}

fn coarse(state: SourceState) -> u8 {
    match state {
        SourceState::Registered => 0,
        SourceState::Active(_) => 1,
        SourceState::Throttled(_) => 2,
        SourceState::Paused => 3,
        SourceState::Detached { .. } => 4,
        SourceState::Quarantined => 5,
        SourceState::Revoked => 6,
    }
}

fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// The runtime's view of the writer passed to `admit`: everything except `has_register`, which
/// the runtime answers from its own register book (authoritative for the port-admitted keys).
struct RuntimeLookup<'a> {
    base: &'a dyn ScopeLookup,
    regs: Option<&'a ScopeRegs>,
}

impl ScopeLookup for RuntimeLookup<'_> {
    fn node_scope(&self, node: gorca_model::ids::NodeKey) -> Option<Scope> {
        self.base.node_scope(node)
    }

    fn was_recent_doc(&self, doc: Option<u64>, pinned: Scope) -> bool {
        self.base.was_recent_doc(doc, pinned)
    }

    fn bind(&self, subject: &Subject, pinned: Scope) -> BindInfo {
        self.base.bind(subject, pinned)
    }

    fn privacy(&self, subject: &Subject) -> PrivacyClass {
        self.base.privacy(subject)
    }

    fn has_register(&self, subject: &Subject, group: GroupCode) -> bool {
        self.regs
            .is_some_and(|regs| regs.is_live(&(subject.clone(), group)))
    }
}

/// The fact-source runtime. One runtime serves every non-primary source; writers call `pump`
/// for their own writer key with their own `ScopeLookup`.
pub struct SourceRuntime {
    cfg: RuntimeConfig,
    clock_ms: Arc<AtomicU64>,
    router: Box<dyn ScopeRouter>,
    next_slot: u32,
    slot_gens: FastMap<u32, u32>,
    free_slots: Vec<u32>,
    sources: FastMap<SourceId, SourceEntry>,
    book: SourceBook,
    epochs: EpochBook,
    attachments: FastMap<(SourceId, Scope), Attachment>,
    ports: FastMap<(SourceId, WriterKey), FactPort>,
    wheel: TimerWheel<TimerKey>,
    timers: FastMap<(SourceId, Scope), ScopeTimers>,
    regs: FastMap<(SourceId, Scope), ScopeRegs>,
    pending_purges: VecDeque<ScopeRegs>,
    parked: FastMap<(SourceId, Scope), Vec<ParkedFact>>,
    parked_due: FastMap<(SourceId, Scope), u64>,
    queues: FastMap<WriterKey, VecDeque<PendingFact>>,
    /// Last `(source, scope)` drained for a writer; the next drain starts strictly after it so
    /// a continuously refilling source/scope cannot starve peers sharing the same writer.
    pending_cursor: FastMap<WriterKey, (SourceId, Scope)>,
    drain_scratch: Vec<Fact>,
    metrics: FastMap<SourceId, SourceMetrics>,
}

impl fmt::Debug for SourceRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceRuntime")
            .field("cfg", &self.cfg)
            .field("clock_ms", &self.clock_ms)
            .field("router", &"<dyn ScopeRouter>")
            .field("next_slot", &self.next_slot)
            .field("slot_gens", &self.slot_gens.len())
            .field("free_slots", &self.free_slots.len())
            .field("sources", &self.sources.len())
            .field("book", &self.book)
            .field("epochs", &self.epochs)
            .field("attachments", &self.attachments.len())
            .field("ports", &self.ports.len())
            .field("wheel", &self.wheel.len())
            .field("timers", &self.timers.len())
            .field("regs", &self.regs.len())
            .field("pending_purges", &self.pending_purges.len())
            .field("parked", &self.parked.len())
            .field("parked_due", &self.parked_due.len())
            .field(
                "queued",
                &self.queues.values().map(VecDeque::len).sum::<usize>(),
            )
            .field("pending_cursor", &self.pending_cursor.len())
            .field("drain_scratch", &self.drain_scratch.capacity())
            .field("metrics", &self.metrics.len())
            .finish()
    }
}

impl SourceRuntime {
    #[must_use]
    pub fn new(cfg: RuntimeConfig) -> SourceRuntime {
        SourceRuntime::with_router(cfg, Box::new(DefaultRouter))
    }

    #[must_use]
    pub fn with_router(cfg: RuntimeConfig, router: Box<dyn ScopeRouter>) -> SourceRuntime {
        SourceRuntime {
            cfg,
            clock_ms: Arc::new(AtomicU64::new(0)),
            router,
            next_slot: 0,
            slot_gens: FastMap::default(),
            free_slots: Vec::new(),
            sources: FastMap::default(),
            book: SourceBook::new(),
            epochs: EpochBook::new(),
            attachments: FastMap::default(),
            ports: FastMap::default(),
            wheel: TimerWheel::new(),
            timers: FastMap::default(),
            regs: FastMap::default(),
            pending_purges: VecDeque::new(),
            parked: FastMap::default(),
            parked_due: FastMap::default(),
            queues: FastMap::default(),
            pending_cursor: FastMap::default(),
            drain_scratch: Vec::new(),
            metrics: FastMap::default(),
        }
    }

    #[must_use]
    pub fn config(&self) -> &RuntimeConfig {
        &self.cfg
    }

    fn touch_clock(&self, now_ms: u64) {
        self.clock_ms.store(now_ms, Ordering::Release);
    }

    fn metrics_mut(&mut self, source: SourceId) -> &mut SourceMetrics {
        self.metrics.entry(source).or_default()
    }

    /// Allocate a source slot and register its descriptor and verified identity.
    pub fn register_source(
        &mut self,
        descriptor: SourceDescriptor,
        identity: StableIdentity,
    ) -> Result<SourceId, RuntimeError> {
        if descriptor.class == SourceClass::Primary {
            return Err(RuntimeError::PrimaryNotSupported);
        }
        if self.sources.len() >= self.cfg.max_sources {
            return Err(RuntimeError::TooManySources);
        }
        let slot = if let Some(slot) = self.free_slots.pop() {
            slot
        } else {
            let slot = if self.next_slot == 0 {
                self.cfg.slot_base
            } else {
                self.next_slot
            };
            let next = slot.checked_add(1).ok_or(RuntimeError::SlotExhausted)?;
            self.next_slot = next;
            slot
        };
        let generation = self.slot_gens.get(&slot).copied().unwrap_or(0);
        let id = SourceId { slot, generation };
        self.sources.insert(
            id,
            SourceEntry {
                descriptor,
                identity,
            },
        );
        self.metrics.entry(id).or_default();
        Ok(id)
    }

    /// Attach one transport-pinned scope to a source. The writer is chosen by the router; the
    /// grant is configured on the source's (source, writer) port and the `Hello` transition runs
    /// immediately.
    pub fn attach(
        &mut self,
        source: SourceId,
        scope: Scope,
        grant: SourceGrant,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.touch_clock(now_ms);
        let Some(entry) = self.sources.get(&source) else {
            return Err(RuntimeError::UnknownSource);
        };
        let descriptor = entry.descriptor.clone();
        let verified_tier = entry.identity.tier;
        let identity = entry.identity.clone();
        if grant.class != descriptor.class {
            return Err(RuntimeError::ClassMismatch);
        }
        if grant.tier != verified_tier {
            return Err(RuntimeError::TierMismatch);
        }
        if grant.anchors != descriptor.anchors || !grant_is_within_policy(&grant) {
            return Err(RuntimeError::GrantOutOfPolicy);
        }
        if let Some(att) = self.attachments.get(&(source, scope)) {
            let writer = att.writer;
            let changed = att.grant != grant;
            let identity_key = self.book.intern(&identity);
            if let Some(att) = self.attachments.get_mut(&(source, scope)) {
                att.identity_key = identity_key;
                if changed {
                    att.grant = grant.clone();
                }
            }
            if changed && let Some(port) = self.ports.get(&(source, writer)) {
                port.configure(scope, grant.rate, grant.max_port_entries);
            }
            // Re-attach (for example the transport reconnected inside the Detach grace):
            // drive `Hello` so the state machine emits `Unmask` and reopens the port.
            self.apply_book_event(
                source,
                scope,
                SourceEvent::Hello { remembered: None },
                now_ms,
                out,
            );
            return Ok(());
        }
        if self.attachments.len() >= self.cfg.max_scopes {
            return Err(RuntimeError::TooManyScopes);
        }
        let identity_key = self.book.intern(&identity);
        let writer = self.router.route(scope);
        let port = self
            .ports
            .entry((source, writer))
            .or_insert_with(|| FactPort::new(source, writer))
            .clone();
        port.configure(scope, grant.rate, grant.max_port_entries);
        port.close(scope);
        self.attachments.insert(
            (source, scope),
            Attachment {
                writer,
                port: port.clone(),
                grant,
                identity_key,
                last_coarse: None,
                cancel: CancellationToken::new(),
            },
        );
        self.metrics.entry(source).or_default();
        self.apply_book_event(
            source,
            scope,
            SourceEvent::Hello { remembered: None },
            now_ms,
            out,
        );
        Ok(())
    }

    /// Apply one state-machine event to an attached scope and emit its effects.
    pub fn apply_event(
        &mut self,
        source: SourceId,
        scope: Scope,
        event: SourceEvent,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.touch_clock(now_ms);
        if !self.sources.contains_key(&source) {
            return Err(RuntimeError::UnknownSource);
        }
        if !self.attachments.contains_key(&(source, scope)) {
            return Err(RuntimeError::NotAttached);
        }
        self.apply_book_event(source, scope, event, now_ms, out);
        Ok(())
    }

    pub fn violation(
        &mut self,
        source: SourceId,
        scope: Scope,
        at_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::Violation { at_ms }, at_ms, out)
    }

    pub fn doc_race(
        &mut self,
        source: SourceId,
        scope: Scope,
        at_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::DocRace { at_ms }, at_ms, out)
    }

    pub fn rate_exceeded(
        &mut self,
        source: SourceId,
        scope: Scope,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::RateExceeded, now_ms, out)
    }

    pub fn transport_closed(
        &mut self,
        source: SourceId,
        scope: Scope,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::TransportClosed, now_ms, out)
    }

    pub fn user_revoke(
        &mut self,
        source: SourceId,
        scope: Scope,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::UserRevoke, now_ms, out)
    }

    pub fn privacy_pause(
        &mut self,
        source: SourceId,
        scope: Scope,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::PrivacyPause, now_ms, out)
    }

    pub fn resume(
        &mut self,
        source: SourceId,
        scope: Scope,
        by_user: bool,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> Result<(), RuntimeError> {
        self.apply_event(source, scope, SourceEvent::Resume { by_user }, now_ms, out)
    }

    /// The source's (source, writer) port handle for an attached scope.
    #[must_use]
    pub fn port(&self, source: SourceId, scope: Scope) -> Option<FactPort> {
        self.attachments
            .get(&(source, scope))
            .map(|att| att.port.clone())
    }

    /// The control handle for a running source actor.
    #[must_use]
    pub fn control(&self, source: SourceId, scope: Scope) -> Option<SourceCtl> {
        let att = self.attachments.get(&(source, scope))?;
        Some(SourceCtl::shared(
            scope,
            att.cancel.clone(),
            Arc::clone(&self.clock_ms),
        ))
    }

    /// The current state of one (source, scope) from the session book.
    #[must_use]
    pub fn state_of(&self, source: SourceId, scope: Scope) -> Option<SourceState> {
        let entry = self.sources.get(&source)?;
        if let Some(att) = self.attachments.get(&(source, scope)) {
            return Some(self.book.state_by_key(att.identity_key, scope));
        }
        Some(self.book.state(&entry.identity, scope))
    }

    /// Offer one fact through the source's port and process overload/collision signals at once.
    pub fn offer(
        &mut self,
        source: SourceId,
        scope: Scope,
        fact: Fact,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> OfferOutcome {
        self.touch_clock(now_ms);
        let Some(att) = self.attachments.get(&(source, scope)) else {
            return OfferOutcome::Rejected(RejectReason::PortClosed);
        };
        let already_throttled = att.last_coarse == Some(2);
        let (outcome, signals) = att
            .port
            .offer_and_take(scope, fact, now_ms, already_throttled);
        self.handle_port_signals(source, scope, signals, now_ms, out);
        outcome
    }

    /// Process one admission slice for `writer`. The slice stops at the 50 us cap (or the
    /// caller's tighter budget) and `more` tells the caller whether to schedule another slice
    /// after its interactive-lane check.
    pub fn pump(
        &mut self,
        writer: WriterKey,
        lookup: &dyn ScopeLookup,
        budget: SliceBudget,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> SliceReport {
        self.touch_clock(now_ms);
        self.sync_port_signals_for(writer, now_ms, out);
        let start = Instant::now();
        let max_micros = self.slice_micros_for(budget);
        let mut report = SliceReport::default();
        if budget.max_facts == 0 || max_micros == 0 {
            report.more = self.writer_has_pending(writer);
            return report;
        }
        loop {
            if report.processed >= budget.max_facts {
                break;
            }
            // Leave a 1 us guard for the fact in flight so the slice (including its own
            // overhead) normally finishes inside the cap rather than just past it.
            if report.processed > 0
                && start.elapsed().as_nanos() >= u128::from(max_micros.saturating_sub(1)) * 1_000
            {
                break;
            }
            let Some(pending) = self.next_pending(writer) else {
                break;
            };
            let outcome = self.process_fact(
                pending.source,
                pending.scope,
                pending.fact,
                lookup,
                now_ms,
                out,
            );
            report.processed += 1;
            match outcome {
                FactOutcome::Stored => report.admitted += 1,
                FactOutcome::Superseded => report.superseded += 1,
                FactOutcome::Duplicate => report.duplicates += 1,
                FactOutcome::Collision => report.collisions += 1,
                FactOutcome::RetractNoop | FactOutcome::Dropped => report.dropped += 1,
                FactOutcome::Parked => report.parked += 1,
                FactOutcome::Rejected => report.rejected += 1,
            }
        }
        report.elapsed_micros = elapsed_us(start);
        report.more = self.queues.get(&writer).is_some_and(|q| !q.is_empty())
            || self.writer_has_pending(writer);
        if report.processed == 0 && !report.more {
            // Still flush any bounded maintenance when there was nothing to admit.
            let _ = self.maintenance(MaintenanceBudget {
                max_entries: self.cfg.maintenance_entries,
            });
        }
        report
    }

    /// Effective slice cap: the caller's budget, the configured cap and the hard 50 us ceiling.
    fn slice_micros_for(&self, budget: SliceBudget) -> u32 {
        budget
            .max_micros
            .min(self.cfg.slice_micros.max(1))
            .min(MAX_SLICE_MICROS)
    }

    /// Drive slices until the queue is empty or `interactive_busy` holds between slices (LB-2).
    /// The round is also bounded by `MAX_ROUND_MICROS` of wall time so a caller that always
    /// reports an idle interactive lane cannot hold the writer for 4096 slices.
    pub fn pump_round(
        &mut self,
        writer: WriterKey,
        lookup: &dyn ScopeLookup,
        budget: SliceBudget,
        now_ms: u64,
        interactive_busy: &dyn Fn() -> bool,
        out: &mut Vec<RuntimeEvent>,
    ) -> SliceReport {
        let mut total = SliceReport::default();
        let mut slices = 0u32;
        let start = Instant::now();
        loop {
            let slice = self.pump(writer, lookup, budget, now_ms, out);
            total.merge(slice);
            slices += 1;
            if !slice.more
                || interactive_busy()
                || slices >= 4096
                || start.elapsed().as_micros() >= u128::from(MAX_ROUND_MICROS)
            {
                break;
            }
        }
        total
    }

    /// Retry the parked facts of one (source, scope), e.g. after the writer's anchor index
    /// changed. Bounded by `max_parked`.
    pub fn retry_parked(
        &mut self,
        source: SourceId,
        scope: Scope,
        lookup: &dyn ScopeLookup,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> RetryReport {
        self.touch_clock(now_ms);
        let key = (source, scope);
        let Some(list) = self.parked.remove(&key) else {
            return RetryReport::default();
        };
        self.parked_due.remove(&key);
        let max_registers = self
            .attachments
            .get(&key)
            .map_or(1, |att| att.grant.max_registers);
        let mut pending: VecDeque<ParkedFact> = list.into();
        let mut survivors: Vec<ParkedFact> = Vec::new();
        let mut report = RetryReport::default();
        while let Some(p) = pending.pop_front() {
            report.retried += 1;
            let live = self
                .state_of(source, scope)
                .is_some_and(SourceState::facts_win);
            if !live || p.expires_at <= now_ms {
                self.metrics_mut(source).parked_dropped += 1;
                report.dropped += 1;
                continue;
            }
            let parked_n = u16::try_from(survivors.len() + pending.len()).unwrap_or(u16::MAX);
            let Some((fact, admission)) = self.admit_one(source, scope, p.fact, lookup, parked_n)
            else {
                report.dropped += 1;
                continue;
            };
            match admission {
                Admission::Admit(admitted) => {
                    let res =
                        self.finish_admitted(source, scope, admitted, max_registers, now_ms, out);
                    if res == FactOutcome::Stored {
                        report.admitted += 1;
                    } else if res == FactOutcome::Collision {
                        report.rejected += 1;
                    }
                }
                Admission::Park => {
                    survivors.push(ParkedFact {
                        fact,
                        expires_at: p.expires_at,
                    });
                    report.parked += 1;
                }
                Admission::Reject(rej) => {
                    self.metrics_mut(source).rejected(rej.reason);
                    self.metrics_mut(source).parked_dropped += 1;
                    report.rejected += 1;
                    self.apply_rejection(source, scope, rej.reason, now_ms, out);
                }
            }
        }
        let live = self
            .state_of(source, scope)
            .is_some_and(SourceState::facts_win);
        if !live {
            if !survivors.is_empty() {
                self.metrics_mut(source).parked_dropped +=
                    u64::try_from(survivors.len()).unwrap_or(u64::MAX);
            }
            return report;
        }
        if let Some(next) = survivors.iter().map(|p| p.expires_at).min() {
            self.parked.insert(key, survivors);
            self.parked_due.insert(key, next);
            self.wheel
                .schedule(next, TimerKey::Parked { source, scope });
        }
        report
    }

    /// Advance timers to `now_ms`: port signals, quiet windows, detach expiry, TTL expiry and
    /// parked-fact expiry, then a bounded maintenance pass.
    pub fn tick(&mut self, now_ms: u64, out: &mut Vec<RuntimeEvent>) -> TickReport {
        self.touch_clock(now_ms);
        self.sync_all_port_signals(now_ms, out);
        let mut due = Vec::new();
        self.wheel.advance(now_ms, |deadline, key| {
            due.push((deadline, key));
        });
        let mut report = TickReport {
            timers_fired: u32::try_from(due.len()).unwrap_or(u32::MAX),
            ..TickReport::default()
        };
        let mut expired = 0u32;
        for (deadline, key) in due {
            match key {
                TimerKey::Quiet { source, scope } => {
                    let due_ok = self
                        .timers
                        .get(&(source, scope))
                        .is_some_and(|t| t.quiet_due == Some(deadline));
                    let throttled = self
                        .state_of(source, scope)
                        .is_some_and(|s| matches!(s, SourceState::Throttled(_)));
                    if due_ok && throttled && self.attachments.contains_key(&(source, scope)) {
                        self.apply_book_event(source, scope, SourceEvent::Quiet, now_ms, out);
                    }
                }
                TimerKey::Detach { source, scope } => {
                    let due_ok = self
                        .timers
                        .get(&(source, scope))
                        .is_some_and(|t| t.detach_due == Some(deadline));
                    let detached = self
                        .state_of(source, scope)
                        .is_some_and(|s| matches!(s, SourceState::Detached { purged: false }));
                    if due_ok && detached && self.attachments.contains_key(&(source, scope)) {
                        self.apply_book_event(
                            source,
                            scope,
                            SourceEvent::DetachExpired,
                            now_ms,
                            out,
                        );
                    }
                }
                TimerKey::Ttl {
                    source,
                    scope,
                    subject,
                    group,
                } => {
                    if deadline > now_ms {
                        self.wheel.schedule(
                            deadline,
                            TimerKey::Ttl {
                                source,
                                scope,
                                subject: subject.clone(),
                                group,
                            },
                        );
                        continue;
                    }
                    let key = (subject.clone(), group);
                    let fire = self
                        .regs
                        .get_mut(&(source, scope))
                        .is_some_and(|regs| regs.expire(&key, deadline));
                    if fire {
                        expired += 1;
                        self.metrics_mut(source).expired += 1;
                        out.push(RuntimeEvent::Expired {
                            source,
                            scope,
                            subject,
                            group,
                        });
                    }
                }
                TimerKey::Parked { source, scope } => {
                    let due_ok = self
                        .parked_due
                        .get(&(source, scope))
                        .is_some_and(|d| *d == deadline);
                    if due_ok && deadline <= now_ms {
                        let dropped = self.expire_parked(source, scope, now_ms);
                        if dropped > 0 {
                            self.metrics_mut(source).parked_dropped += dropped;
                        }
                    }
                }
            }
        }
        report.expired = expired;
        report.maintenance = self.maintenance(MaintenanceBudget {
            max_entries: self.cfg.maintenance_entries,
        });
        report
    }

    /// Release pending purges and closed port maps in bounded chunks (background lane).
    pub fn maintenance(&mut self, budget: MaintenanceBudget) -> MaintenanceReport {
        let max = budget.max_entries.max(1);
        let mut purged_entries = 0usize;
        while purged_entries < max {
            let Some(front) = self.pending_purges.front_mut() else {
                break;
            };
            if front.is_empty() {
                self.pending_purges.pop_front();
                continue;
            }
            if front.pop_entry() {
                purged_entries += 1;
            }
        }
        while self.pending_purges.front().is_some_and(ScopeRegs::is_empty) {
            self.pending_purges.pop_front();
        }
        let mut port_entries = 0usize;
        if purged_entries < max {
            let remaining = max - purged_entries;
            let mut keys: Vec<(SourceId, WriterKey)> = self.ports.keys().copied().collect();
            keys.sort();
            for key in keys {
                if port_entries >= remaining {
                    break;
                }
                if let Some(port) = self.ports.get(&key) {
                    port_entries += port.sweep_dead(remaining - port_entries);
                }
            }
        }
        if self.wheel.len() > self.wheel_limit() {
            self.rebuild_wheel();
        }
        MaintenanceReport {
            purged_entries,
            port_entries,
        }
    }

    /// Release one source: purge its scopes and free its slot (the slot is recycled with a new
    /// generation). Session memory keyed by the stable peer is kept (M-7).
    pub fn release_source(&mut self, source: SourceId, now_ms: u64, out: &mut Vec<RuntimeEvent>) {
        self.touch_clock(now_ms);
        let Some(entry) = self.sources.get(&source).cloned() else {
            return;
        };
        let identity = entry.identity;
        let mut scopes: Vec<Scope> = self
            .attachments
            .keys()
            .filter(|(s, _)| *s == source)
            .map(|(_, sc)| *sc)
            .collect();
        scopes.sort();
        for scope in scopes {
            let writer = self.attachments.get(&(source, scope)).map(|a| a.writer);
            if let Some(port) = writer.and_then(|w| self.ports.get(&(source, w)).cloned()) {
                port.close(scope);
                port.remove_scope(scope);
            }
            let dropped = self.drop_queued(source, scope);
            if dropped > 0 {
                self.metrics_mut(source).dropped_on_mask += dropped;
            }
            let parked = self.clear_parked(source, scope);
            if parked > 0 {
                self.metrics_mut(source).parked_dropped += parked;
            }
            self.begin_purge_regs(source, scope);
            let state = self.book.state(&identity, scope);
            if matches!(state, SourceState::Active(_) | SourceState::Throttled(_)) {
                let _ = self
                    .book
                    .apply(&identity, scope, SourceEvent::TransportClosed, now_ms);
            }
            let _ = self
                .book
                .apply(&identity, scope, SourceEvent::DetachExpired, now_ms);
            self.timers.remove(&(source, scope));
            let message = self.epochs.bump(source, scope, MaskKind::Purge);
            out.push(RuntimeEvent::Released {
                source,
                scope,
                epoch: message.epoch,
            });
            self.metrics_mut(source).released_scopes += 1;
            if let Some(att) = self.attachments.remove(&(source, scope)) {
                att.cancel.cancel();
            }
            self.epochs.remove(source, scope);
        }
        self.ports.retain(|(s, _), _| *s != source);
        self.sources.remove(&source);
        self.metrics.remove(&source);
        let generation = self.slot_gens.entry(source.slot).or_insert(0);
        *generation = generation.wrapping_add(1);
        self.free_slots.push(source.slot);
    }

    /// Forget a closed document/scope across every source (bounded state on navigation).
    pub fn forget_scope(&mut self, scope: Scope) {
        let keys: Vec<(SourceId, Scope)> = self
            .attachments
            .keys()
            .filter(|(_, sc)| *sc == scope)
            .copied()
            .collect();
        let mut writers: Vec<(SourceId, Option<WriterKey>)> = Vec::new();
        for (source, _) in keys {
            let writer = self.attachments.get(&(source, scope)).map(|a| a.writer);
            if let Some(port) = writer.and_then(|w| self.ports.get(&(source, w)).cloned()) {
                port.close(scope);
                port.remove_scope(scope);
            }
            let dropped = self.drop_queued(source, scope);
            if dropped > 0 {
                self.metrics_mut(source).dropped_on_mask += dropped;
            }
            let parked = self.clear_parked(source, scope);
            if parked > 0 {
                self.metrics_mut(source).parked_dropped += parked;
            }
            self.begin_purge_regs(source, scope);
            self.timers.remove(&(source, scope));
            if let Some(att) = self.attachments.remove(&(source, scope)) {
                att.cancel.cancel();
            }
            writers.push((source, writer));
        }
        for (source, _) in writers {
            self.epochs.remove(source, scope);
        }
        self.book.forget_scope(scope);
        self.epochs.forget_scope(scope);
        self.ports.retain(|_, port| port.scope_count() > 0);
    }

    /// Health and redacted counters of every live source (sorted by source id).
    #[must_use]
    pub fn health(&self) -> Vec<SourceHealth> {
        let mut sources: Vec<SourceId> = self.sources.keys().copied().collect();
        sources.sort();
        let mut out = Vec::with_capacity(sources.len());
        for source in sources {
            let Some(entry) = self.sources.get(&source) else {
                continue;
            };
            let mut scopes: Vec<(Scope, SourceState)> = self
                .attachments
                .keys()
                .filter(|(s, _)| *s == source)
                .map(|(_, scope)| (*scope, self.book.state(&entry.identity, *scope)))
                .collect();
            scopes.sort_by_key(|(sc, _)| *sc);
            let registers: u32 = self
                .regs
                .iter()
                .filter(|((s, _), _)| *s == source)
                .map(|(_, r)| u32::try_from(r.live_len()).unwrap_or(u32::MAX))
                .fold(0u32, u32::saturating_add);
            let parked: u16 = self
                .parked
                .iter()
                .filter(|((s, _), _)| *s == source)
                .map(|(_, p)| u16::try_from(p.len()).unwrap_or(u16::MAX))
                .fold(0u16, u16::saturating_add);
            let ports = self
                .ports
                .iter()
                .filter(|((s, _), _)| *s == source)
                .fold(PortStats::default(), |acc, (_, port)| {
                    acc.add_port_stats(port.total_stats())
                });
            out.push(SourceHealth {
                source,
                name: Arc::clone(&entry.descriptor.name),
                class: entry.descriptor.class,
                tier: entry.identity.tier,
                scopes,
                registers,
                parked,
                ports,
                metrics: self.metrics.get(&source).cloned().unwrap_or_default(),
            });
        }
        out
    }

    /// A bounded, redacted diagnostics snapshot (counters and source metadata only).
    #[must_use]
    pub fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            sources: self.health(),
            pending_purges: self.pending_purges.iter().map(ScopeRegs::len).sum(),
            timer_entries: self.wheel.len(),
            queued_facts: self.queues.values().map(VecDeque::len).sum(),
            dead_port_entries: self.ports.values().map(FactPort::dead_entries).sum(),
        }
    }

    // ---- internals ---------------------------------------------------------------------------

    fn apply_rejection(
        &mut self,
        source: SourceId,
        scope: Scope,
        reason: RejectReason,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) {
        match reason.severity() {
            Severity::Violation => self.apply_book_event(
                source,
                scope,
                SourceEvent::Violation { at_ms: now_ms },
                now_ms,
                out,
            ),
            Severity::Overload => {
                self.apply_book_event(source, scope, SourceEvent::RateExceeded, now_ms, out);
            }
            Severity::Benign => {}
        }
    }

    /// Every attachment whose registered stable identity equals `identity` at `scope`, sorted
    /// by `(SourceId, Scope)`. Multiple source slots that alias one identity are all returned.
    fn attachments_for_identity(
        &self,
        identity: &StableIdentity,
        scope: Scope,
    ) -> Vec<(SourceId, Scope)> {
        let mut targets: Vec<(SourceId, Scope)> = self
            .attachments
            .keys()
            .filter_map(|(sid, sc)| {
                if *sc != scope {
                    return None;
                }
                let entry = self.sources.get(sid)?;
                (entry.identity == *identity).then_some((*sid, *sc))
            })
            .collect();
        targets.sort_unstable();
        targets
    }

    #[allow(clippy::too_many_lines)]
    fn apply_book_event(
        &mut self,
        source: SourceId,
        scope: Scope,
        event: SourceEvent,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) {
        let Some(entry) = self.sources.get(&source) else {
            return;
        };
        let identity = entry.identity.clone();
        if matches!(event, SourceEvent::Violation { .. }) {
            self.metrics_mut(source).violations += 1;
        }
        // Only the scopes the book actually changed are processed, mapped per stable identity
        // (two named sources may share a peer and scope; MF-R2-1) and sorted by `(source, scope)`
        // so event order is deterministic and independent of map iteration (MF-7/SF-3).
        let raw_changes = self.book.apply_tracked(&identity, scope, event, now_ms);
        let mut changes: Vec<(SourceId, Scope, SourceState, Vec<SourceEffect>)> = Vec::new();
        for change in raw_changes {
            for (tsid, tscope) in self.attachments_for_identity(&change.identity, change.scope) {
                changes.push((tsid, tscope, change.after, change.effects.clone()));
            }
        }
        changes.sort_by_key(|a| (a.0, a.1));
        let mut acc: BTreeMap<(SourceId, Scope), AccEffect> = BTreeMap::new();
        for (tsid, tscope, _, effects) in &changes {
            let a = acc.entry((*tsid, *tscope)).or_default();
            for effect in effects {
                match *effect {
                    SourceEffect::Mask => a.mask = true,
                    SourceEffect::Unmask => a.unmask = true,
                    SourceEffect::PurgeRegisters => a.purge = true,
                    SourceEffect::ReFuseFocus => a.refocus = true,
                    SourceEffect::Notice(n) => a.notices.push(n),
                    SourceEffect::Remember(_)
                    | SourceEffect::ClosePort
                    | SourceEffect::OpenPort
                    | SourceEffect::ForgetScope
                    | SourceEffect::ForgetAll => {}
                }
            }
        }
        let mut seen_notices: Vec<(SourceId, Notice)> = Vec::new();
        for (tsid, tscope, new_state, _) in changes {
            let Some(att) = self.attachments.get(&(tsid, tscope)) else {
                continue;
            };
            let writer = att.writer;
            let old_coarse = att.last_coarse;
            let a = acc.remove(&(tsid, tscope)).unwrap_or_default();
            let new_coarse = coarse(new_state);
            let state_changed = old_coarse != Some(new_coarse);
            let epoch_effect = state_changed || a.mask || a.unmask || a.purge;
            let kind = if matches!(new_state, SourceState::Revoked) {
                MaskKind::Revoke
            } else if a.purge {
                MaskKind::Purge
            } else if new_state.facts_win() {
                MaskKind::Unmask
            } else {
                MaskKind::Mask
            };
            let port = self.ports.get(&(tsid, writer)).cloned();
            if let Some(att) = self.attachments.get_mut(&(tsid, tscope)) {
                att.last_coarse = Some(new_coarse);
            }
            if new_state.facts_win() {
                if let Some(port) = &port {
                    port.open(tscope);
                }
                let need_new = self
                    .attachments
                    .get(&(tsid, tscope))
                    .is_some_and(|att| att.cancel.is_cancelled());
                if need_new && let Some(att) = self.attachments.get_mut(&(tsid, tscope)) {
                    att.cancel = CancellationToken::new();
                }
            } else {
                if let Some(port) = &port {
                    port.close(tscope);
                }
                let dropped = self.drop_queued(tsid, tscope);
                if dropped > 0 {
                    self.metrics_mut(tsid).dropped_on_mask += dropped;
                }
                let parked = self.clear_parked(tsid, tscope);
                if parked > 0 {
                    self.metrics_mut(tsid).parked_dropped += parked;
                }
                if let Some(att) = self.attachments.get(&(tsid, tscope)) {
                    att.cancel.cancel();
                }
            }
            if a.purge {
                self.begin_purge_regs(tsid, tscope);
                let dropped = self.drop_queued(tsid, tscope);
                if dropped > 0 {
                    self.metrics_mut(tsid).dropped_on_mask += dropped;
                }
                let parked = self.clear_parked(tsid, tscope);
                if parked > 0 {
                    self.metrics_mut(tsid).parked_dropped += parked;
                }
            }
            let detached_unpurged = matches!(new_state, SourceState::Detached { purged: false });
            let detached_purged = matches!(new_state, SourceState::Detached { purged: true });
            if matches!(new_state, SourceState::Throttled(_)) {
                let refresh = state_changed || matches!(event, SourceEvent::RateExceeded);
                if refresh {
                    let due = now_ms.saturating_add(self.cfg.quiet_ms);
                    self.timers.entry((tsid, tscope)).or_default().quiet_due = Some(due);
                    self.wheel.schedule(
                        due,
                        TimerKey::Quiet {
                            source: tsid,
                            scope: tscope,
                        },
                    );
                }
            } else if (state_changed || new_state.facts_win())
                && let Some(t) = self.timers.get_mut(&(tsid, tscope))
            {
                t.quiet_due = None;
                if !detached_unpurged {
                    t.detach_due = None;
                }
            }
            if detached_unpurged && state_changed {
                let due = now_ms.saturating_add(self.cfg.detach_ms);
                self.timers.entry((tsid, tscope)).or_default().detach_due = Some(due);
                self.wheel.schedule(
                    due,
                    TimerKey::Detach {
                        source: tsid,
                        scope: tscope,
                    },
                );
            }
            if epoch_effect {
                let message = self.epochs.bump(tsid, tscope, kind);
                out.push(RuntimeEvent::Epoch {
                    message,
                    state: new_state,
                    refocus: a.refocus,
                    purge: a.purge,
                });
                let m = self.metrics_mut(tsid);
                if state_changed {
                    m.transitions += 1;
                    match new_state {
                        SourceState::Throttled(_) => m.throttles += 1,
                        SourceState::Quarantined => m.quarantines += 1,
                        SourceState::Paused => m.pauses += 1,
                        _ => {}
                    }
                }
                match kind {
                    MaskKind::Mask => m.masks += 1,
                    MaskKind::Unmask => m.unmasks += 1,
                    MaskKind::Revoke => m.revokes += 1,
                    MaskKind::Purge => m.purges += 1,
                }
            }
            if state_changed
                && matches!(new_state, SourceState::Active(_))
                && matches!(event, SourceEvent::Quiet)
            {
                self.metrics_mut(tsid).quiets += 1;
            }
            for notice in a.notices {
                if !seen_notices.contains(&(tsid, notice)) {
                    seen_notices.push((tsid, notice));
                    out.push(RuntimeEvent::Notice {
                        source: tsid,
                        scope: tscope,
                        notice,
                    });
                    self.metrics_mut(tsid).notices += 1;
                }
            }
            if detached_purged {
                self.remove_attachment(tsid, tscope);
            }
        }
    }

    fn remove_attachment(&mut self, source: SourceId, scope: Scope) {
        let writer = self.attachments.get(&(source, scope)).map(|a| a.writer);
        if let Some(port) = writer.and_then(|w| self.ports.get(&(source, w)).cloned()) {
            port.close(scope);
            port.remove_scope(scope);
        }
        let dropped = self.drop_queued(source, scope);
        if dropped > 0 {
            self.metrics_mut(source).dropped_on_mask += dropped;
        }
        let parked = self.clear_parked(source, scope);
        if parked > 0 {
            self.metrics_mut(source).parked_dropped += parked;
        }
        self.begin_purge_regs(source, scope);
        self.timers.remove(&(source, scope));
        self.parked_due.remove(&(source, scope));
        if let Some(att) = self.attachments.remove(&(source, scope)) {
            att.cancel.cancel();
        }
        self.ports.retain(|_, port| port.scope_count() > 0);
    }

    fn begin_purge_regs(&mut self, source: SourceId, scope: Scope) {
        if let Some(regs) = self.regs.remove(&(source, scope))
            && !regs.is_empty()
        {
            self.pending_purges.push_back(regs);
        }
        self.parked_due.remove(&(source, scope));
    }

    fn clear_parked(&mut self, source: SourceId, scope: Scope) -> u64 {
        let removed = self
            .parked
            .remove(&(source, scope))
            .map_or(0, |v| u64::try_from(v.len()).unwrap_or(u64::MAX));
        self.parked_due.remove(&(source, scope));
        removed
    }

    fn drop_queued(&mut self, source: SourceId, scope: Scope) -> u64 {
        let mut dropped = 0u64;
        for queue in self.queues.values_mut() {
            let before = queue.len();
            queue.retain(|p| !(p.source == source && p.scope == scope));
            dropped += u64::try_from(before - queue.len()).unwrap_or(0);
        }
        dropped
    }

    fn admit_one(
        &self,
        source: SourceId,
        scope: Scope,
        fact: Fact,
        lookup: &dyn ScopeLookup,
        parked_count: u16,
    ) -> Option<(Fact, Admission)> {
        let att = self.attachments.get(&(source, scope))?;
        Some(self.admit_with(&att.grant, source, scope, fact, lookup, parked_count))
    }

    fn admit_with(
        &self,
        grant: &SourceGrant,
        source: SourceId,
        scope: Scope,
        mut fact: Fact,
        lookup: &dyn ScopeLookup,
        parked_count: u16,
    ) -> (Fact, Admission) {
        fact.ttl_ms = self.cfg.ttl_policy.resolve(
            grant.class,
            fact.ttl_ms,
            matches!(fact.value, FactValue::Retract),
        );
        let regs = self.regs.get(&(source, scope));
        let registers = regs.map_or(0, |r| u32::try_from(r.live_len()).unwrap_or(u32::MAX));
        let wrapper = RuntimeLookup { base: lookup, regs };
        let view = ScopeView {
            pinned: scope,
            lookup: &wrapper,
            registers,
            parked: parked_count,
        };
        let admission = admit(&fact, grant, &view);
        (fact, admission)
    }

    fn process_fact(
        &mut self,
        source: SourceId,
        scope: Scope,
        fact: Fact,
        lookup: &dyn ScopeLookup,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> FactOutcome {
        let Some(att) = self.attachments.get(&(source, scope)) else {
            return FactOutcome::Dropped;
        };
        // Fail closed on the session book's state for this (identity, scope), not only the
        // cached coarse state; both must say facts may win (MF-R2-1). The interned identity
        // handle keeps this lookup O(1) and allocation-free on the per-fact path.
        let identity_key = att.identity_key;
        let book_live = self.book.state_by_key(identity_key, scope).facts_win();
        let cached_live = att.last_coarse.is_some_and(|c| c == 1 || c == 2);
        if !book_live || !cached_live {
            return FactOutcome::Dropped;
        }
        let max_registers = att.grant.max_registers;
        let parked_count = self.parked_count(source, scope);
        let (fact, admission) =
            self.admit_with(&att.grant, source, scope, fact, lookup, parked_count);
        match admission {
            Admission::Admit(admitted) => {
                self.finish_admitted(source, scope, admitted, max_registers, now_ms, out)
            }
            Admission::Park => {
                let mut bounded = fact;
                let truncated = truncate_page_strings(&mut bounded);
                if truncated > 0 {
                    self.metrics_mut(source).truncated += u64::from(truncated);
                }
                if self.park_fact(source, scope, bounded, now_ms) {
                    self.metrics_mut(source).parked += 1;
                }
                FactOutcome::Parked
            }
            Admission::Reject(rej) => {
                self.metrics_mut(source).rejected(rej.reason);
                self.apply_rejection(source, scope, rej.reason, now_ms, out);
                FactOutcome::Rejected
            }
        }
    }

    fn finish_admitted(
        &mut self,
        source: SourceId,
        scope: Scope,
        admitted: Admitted,
        max_registers: u32,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) -> FactOutcome {
        let subject = admitted.fact.subject.clone();
        let group = admitted.fact.group;
        let key = (subject.clone(), group);
        let seq = admitted.fact.seq;
        let ttl = admitted.fact.ttl_ms;
        let truncated = admitted.truncated;
        let deadline = ttl.map(|t| now_ms.saturating_add(u64::from(t)));
        let is_retract = matches!(admitted.fact.value, FactValue::Retract);
        let outcome = {
            let regs = self.regs.entry((source, scope)).or_default();
            let max_live = usize::try_from(max_registers).unwrap_or(usize::MAX);
            regs.store(
                key,
                RegUpdate {
                    seq,
                    fact: &admitted.fact,
                    ttl_ms: ttl,
                    deadline,
                    is_retract,
                    max_live,
                },
            )
        };
        match outcome {
            FactOutcome::Stored => {
                {
                    let metrics = self.metrics_mut(source);
                    metrics.admitted += 1;
                    metrics.truncated += u64::from(truncated);
                }
                if let Some(deadline) = deadline {
                    self.wheel.schedule(
                        deadline,
                        TimerKey::Ttl {
                            source,
                            scope,
                            subject,
                            group,
                        },
                    );
                    if self.wheel.len() > self.wheel_limit() {
                        self.rebuild_wheel();
                    }
                }
                out.push(RuntimeEvent::Admitted {
                    source,
                    scope,
                    admitted: Box::new(admitted),
                });
                FactOutcome::Stored
            }
            FactOutcome::Superseded => {
                self.metrics_mut(source).superseded += 1;
                FactOutcome::Superseded
            }
            FactOutcome::Duplicate => {
                self.metrics_mut(source).duplicates += 1;
                FactOutcome::Duplicate
            }
            FactOutcome::Collision => {
                self.metrics_mut(source).admission_seq_collisions += 1;
                self.apply_book_event(
                    source,
                    scope,
                    SourceEvent::Violation { at_ms: now_ms },
                    now_ms,
                    out,
                );
                FactOutcome::Collision
            }
            FactOutcome::RetractNoop => {
                self.metrics_mut(source).retract_noops += 1;
                FactOutcome::RetractNoop
            }
            FactOutcome::Parked | FactOutcome::Rejected | FactOutcome::Dropped => {
                FactOutcome::Dropped
            }
        }
    }

    fn parked_count(&self, source: SourceId, scope: Scope) -> u16 {
        if self.parked.is_empty() {
            return 0;
        }
        self.parked
            .get(&(source, scope))
            .map_or(0, |v| u16::try_from(v.len()).unwrap_or(u16::MAX))
    }

    fn park_fact(&mut self, source: SourceId, scope: Scope, fact: Fact, now_ms: u64) -> bool {
        let key = (source, scope);
        let expires_at = now_ms.saturating_add(self.cfg.parked_ttl_ms);
        let list = self.parked.entry(key).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|p| p.fact.subject == fact.subject && p.fact.group == fact.group)
        {
            if fact.seq <= existing.fact.seq {
                return false;
            }
            existing.fact = fact;
            existing.expires_at = expires_at;
        } else {
            list.push(ParkedFact { fact, expires_at });
        }
        let due = self.parked_due.get(&key).copied();
        if due.is_none_or(|d| expires_at < d) {
            self.parked_due.insert(key, expires_at);
            self.wheel
                .schedule(expires_at, TimerKey::Parked { source, scope });
        }
        true
    }

    fn expire_parked(&mut self, source: SourceId, scope: Scope, now_ms: u64) -> u64 {
        let key = (source, scope);
        let Some(list) = self.parked.get_mut(&key) else {
            self.parked_due.remove(&key);
            return 0;
        };
        let before = list.len();
        list.retain(|p| p.expires_at > now_ms);
        let dropped = u64::try_from(before - list.len()).unwrap_or(0);
        if list.is_empty() {
            self.parked.remove(&key);
            self.parked_due.remove(&key);
        } else {
            let next = list.iter().map(|p| p.expires_at).min();
            if let Some(next) = next {
                self.parked_due.insert(key, next);
                self.wheel
                    .schedule(next, TimerKey::Parked { source, scope });
            }
        }
        dropped
    }

    /// Pop the next pending fact for `writer`: from its queue, else drain the next pending
    /// `(source, scope)` in round-robin order after the writer's cursor into the reusable
    /// scratch buffer and queue the rest. The port keeps scopes in FIFO activation order, so a
    /// continuously refilling low source/scope cannot starve peers (SF-2).
    fn next_pending(&mut self, writer: WriterKey) -> Option<PendingFact> {
        if let Some(queue) = self.queues.get_mut(&writer)
            && let Some(p) = queue.pop_front()
        {
            return Some(p);
        }
        // A writer usually owns one pending port: drain it directly under one lock, skipping
        // the peek pass. With several pending ports, keep the round-robin cursor selection.
        // `has_pending` is a lock-free mirror, so empty ports cost no lock.
        let mut single: Option<(SourceId, &FactPort)> = None;
        let mut multiple = false;
        for ((source, w), port) in &self.ports {
            if *w != writer || !port.has_pending() {
                continue;
            }
            if single.is_some() {
                multiple = true;
                break;
            }
            single = Some((*source, port));
        }
        let mut buf = std::mem::take(&mut self.drain_scratch);
        let (source, scope, was_multiple) = if multiple {
            let cursor = self.pending_cursor.get(&writer).copied();
            let mut best_after: Option<(SourceId, Scope, &FactPort)> = None;
            let mut best_any: Option<(SourceId, Scope, &FactPort)> = None;
            for ((source, w), port) in &self.ports {
                if *w != writer {
                    continue;
                }
                let Some(scope) = port.peek_pending_scope() else {
                    continue;
                };
                let key = (*source, scope);
                let slot = if cursor.is_none_or(|c| key > c) {
                    &mut best_after
                } else {
                    &mut best_any
                };
                if slot.as_ref().is_none_or(|(bs, bsc, _)| key < (*bs, *bsc)) {
                    *slot = Some((*source, scope, port));
                }
            }
            let Some((source, _, port)) = best_after.or(best_any) else {
                self.drain_scratch = buf;
                return None;
            };
            let Some(scope) = port.drain_next_into(&mut buf) else {
                self.drain_scratch = buf;
                return None;
            };
            (source, scope, true)
        } else {
            let Some((source, port)) = single else {
                self.drain_scratch = buf;
                return None;
            };
            let Some(scope) = port.drain_next_into(&mut buf) else {
                self.drain_scratch = buf;
                return None;
            };
            (source, scope, false)
        };
        if was_multiple {
            self.pending_cursor.insert(writer, (source, scope));
        }
        let first = {
            let mut iter = buf.drain(..);
            let first = iter.next();
            if first.is_some() && iter.len() > 0 {
                let queue = self.queues.entry(writer).or_default();
                for fact in iter {
                    queue.push_back(PendingFact {
                        source,
                        scope,
                        fact,
                    });
                }
            }
            first
        };
        self.drain_scratch = buf;
        first.map(|fact| PendingFact {
            source,
            scope,
            fact,
        })
    }

    fn writer_has_pending(&self, writer: WriterKey) -> bool {
        self.ports
            .iter()
            .any(|((_, w), port)| *w == writer && port.has_pending())
    }

    fn sync_all_port_signals(&mut self, now_ms: u64, out: &mut Vec<RuntimeEvent>) {
        let mut ports: Vec<(SourceId, WriterKey, FactPort)> = self
            .ports
            .iter()
            .map(|((s, w), p)| (*s, *w, p.clone()))
            .collect();
        ports.sort_by_key(|(s, w, _)| (*s, *w));
        for (source, _, port) in ports {
            for (scope, signals) in port.take_all_signals() {
                self.handle_port_signals(source, scope, signals, now_ms, out);
            }
        }
    }

    fn sync_port_signals_for(
        &mut self,
        writer: WriterKey,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) {
        if !self
            .ports
            .iter()
            .any(|((_, w), p)| *w == writer && p.has_signals())
        {
            return;
        }
        let mut ports: Vec<(SourceId, FactPort)> = self
            .ports
            .iter()
            .filter(|((_, w), p)| *w == writer && p.has_signals())
            .map(|((s, _), p)| (*s, p.clone()))
            .collect();
        ports.sort_by_key(|(s, _)| *s);
        for (source, port) in ports {
            for (scope, signals) in port.take_all_signals() {
                self.handle_port_signals(source, scope, signals, now_ms, out);
            }
        }
    }

    fn handle_port_signals(
        &mut self,
        source: SourceId,
        scope: Scope,
        signals: PortSignals,
        now_ms: u64,
        out: &mut Vec<RuntimeEvent>,
    ) {
        if signals.is_empty() || !self.attachments.contains_key(&(source, scope)) {
            return;
        }
        if signals.collisions > 0 {
            let n = signals.collisions.min(4);
            for _ in 0..n {
                self.apply_book_event(
                    source,
                    scope,
                    SourceEvent::Violation { at_ms: now_ms },
                    now_ms,
                    out,
                );
            }
        }
        if signals.overloaded {
            self.apply_book_event(source, scope, SourceEvent::RateExceeded, now_ms, out);
        }
    }

    fn wheel_limit(&self) -> usize {
        let regs: usize = self.regs.values().map(ScopeRegs::len).sum();
        regs.saturating_mul(4)
            .saturating_add(self.attachments.len().saturating_mul(8))
            .saturating_add(2048)
            .max(4096)
    }

    fn rebuild_wheel(&mut self) {
        self.wheel.clear();
        let mut items: Vec<(u64, TimerKey)> = Vec::new();
        for ((source, scope), regs) in &self.regs {
            for (key, meta) in regs.iter() {
                if let Some(deadline) = meta.ttl_deadline
                    && !meta.expires_sent
                {
                    items.push((
                        deadline,
                        TimerKey::Ttl {
                            source: *source,
                            scope: *scope,
                            subject: key.0.clone(),
                            group: key.1,
                        },
                    ));
                }
            }
        }
        for ((source, scope), timers) in &self.timers {
            if let Some(deadline) = timers.quiet_due
                && self
                    .state_of(*source, *scope)
                    .is_some_and(|s| matches!(s, SourceState::Throttled(_)))
            {
                items.push((
                    deadline,
                    TimerKey::Quiet {
                        source: *source,
                        scope: *scope,
                    },
                ));
            }
            if let Some(deadline) = timers.detach_due
                && self
                    .state_of(*source, *scope)
                    .is_some_and(|s| matches!(s, SourceState::Detached { purged: false }))
            {
                items.push((
                    deadline,
                    TimerKey::Detach {
                        source: *source,
                        scope: *scope,
                    },
                ));
            }
        }
        for ((source, scope), deadline) in &self.parked_due {
            items.push((
                *deadline,
                TimerKey::Parked {
                    source: *source,
                    scope: *scope,
                },
            ));
        }
        items.sort_by_cached_key(|(deadline, key)| (*deadline, format!("{key:?}")));
        for (deadline, key) in items {
            self.wheel.schedule(deadline, key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::fact::{BindGen, PropValue};
    use gorca_model::ids::{AppId, ConnectorId, LocalId, NodeKey};
    use gorca_model::sem::{BindQuality, Group};

    use crate::fixture::{first_party_descriptor, first_party_identity};
    use crate::policy::{GrantPolicy, GrantRequest};

    fn node_key(local: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(local),
        }
    }

    #[test]
    fn scope_regs_live_counter_and_bounded_tombstones() {
        fn key(local: u64) -> RegKey {
            (Subject::Node(node_key(local)), Group::Name.group_code())
        }

        fn fact(local: u64, seq: u64, name: &str) -> Fact {
            Fact {
                subject: Subject::Node(node_key(local)),
                group: Group::Name.group_code(),
                value: FactValue::Value(PropValue::Name(Arc::from(name))),
                seq: SrcSeq(seq),
                conf: Confidence::from_p_milli(950),
                basis: Basis::None,
                ttl_ms: Some(1_000),
            }
        }

        let store = |regs: &mut ScopeRegs, local: u64, f: &Fact, deadline: u64, max_live: usize| {
            regs.store(
                key(local),
                RegUpdate {
                    seq: f.seq,
                    fact: f,
                    ttl_ms: Some(1_000),
                    deadline: Some(deadline),
                    is_retract: false,
                    max_live,
                },
            )
        };

        let mut regs = ScopeRegs::default();
        for local in 0..4u64 {
            let f = fact(local, 1, &format!("v{local}"));
            assert_eq!(
                store(&mut regs, local, &f, 100 - local * 5, usize::MAX),
                FactOutcome::Stored
            );
        }
        assert_eq!(regs.live_len(), 4);
        assert!(regs.expire(&key(0), 100));
        assert!(!regs.expire(&key(0), 100), "double expire is a no-op");
        assert_eq!(regs.live_len(), 3);
        assert!(regs.expire(&key(1), 95));
        assert!(regs.expire(&key(2), 90));
        assert_eq!(regs.live_len(), 1);
        assert!(regs.expire(&key(3), 85));
        assert_eq!(regs.live_len(), 0);

        // A newer sequence revives a tombstone and restores the live count.
        let revived = fact(0, 2, "revived");
        assert_eq!(
            store(&mut regs, 0, &revived, 200, usize::MAX),
            FactOutcome::Stored
        );
        assert_eq!(regs.live_len(), 1);
        assert!(regs.is_live(&key(0)));

        // Trim removes the earliest-deadline tombstone and keeps total entries bounded.
        let extra = fact(4, 1, "v4");
        assert_eq!(store(&mut regs, 4, &extra, 80, 2), FactOutcome::Stored);
        assert_eq!(regs.len(), 4);
        assert!(
            !regs.map.contains_key(&key(3)),
            "earliest tombstone is evicted"
        );
        assert!(regs.map.contains_key(&key(2)));
        assert!(regs.map.contains_key(&key(1)));
        assert!(
            regs.map.contains_key(&key(0)),
            "revived register stays live"
        );
        assert_eq!(regs.live_len(), 2);
        assert_eq!(regs.keys.len(), regs.len());
    }

    #[test]
    fn revive_only_cycles_keep_tombstone_heap_bounded() {
        fn key(local: u64) -> RegKey {
            (Subject::Node(node_key(local)), Group::Name.group_code())
        }

        fn fact(local: u64, seq: u64, name: &str) -> Fact {
            Fact {
                subject: Subject::Node(node_key(local)),
                group: Group::Name.group_code(),
                value: FactValue::Value(PropValue::Name(Arc::from(name))),
                seq: SrcSeq(seq),
                conf: Confidence::from_p_milli(950),
                basis: Basis::None,
                ttl_ms: Some(1_000),
            }
        }

        let store = |regs: &mut ScopeRegs, f: &Fact, deadline: u64, max_live: usize| {
            regs.store(
                key(0),
                RegUpdate {
                    seq: f.seq,
                    fact: f,
                    ttl_ms: Some(1_000),
                    deadline: Some(deadline),
                    is_retract: false,
                    max_live,
                },
            )
        };

        // One key expiring and reviving repeatedly must not accumulate one stale heap entry per
        // cycle (R3-4).
        let mut regs = ScopeRegs::default();
        let max_live = 16;
        let mut seq = 1u64;
        let seed = fact(0, seq, "v1");
        assert_eq!(
            store(&mut regs, &seed, 1_000, max_live),
            FactOutcome::Stored
        );
        let mut max_heap = 0usize;
        for cycle in 0..5_000u64 {
            let deadline = 1_000 + cycle;
            assert!(regs.expire(&key(0), deadline));
            assert_eq!(regs.live_len(), 0);
            seq += 1;
            let revived = fact(0, seq, "revived");
            assert_eq!(
                store(&mut regs, &revived, deadline + 1, max_live),
                FactOutcome::Stored
            );
            assert_eq!(regs.live_len(), 1);
            assert_eq!(regs.len(), 1);
            max_heap = max_heap.max(regs.tombstones.len());
            assert!(
                regs.tombstones.len() <= 128,
                "tombstone heap grew to {} at cycle {cycle}",
                regs.tombstones.len()
            );
        }
        assert!(max_heap <= 128, "peak tombstone heap was {max_heap}");
        assert_eq!(regs.live_len(), 1);
        assert_eq!(regs.len(), 1);
        assert!(regs.is_live(&key(0)));

        // Deadline-ordered eviction still picks the earliest valid tombstone after churn.
        let mut regs = ScopeRegs::default();
        let mut seq = 0u64;
        for local in 0..2u64 {
            seq += 1;
            let f = fact(local, seq, "live");
            regs.store(
                key(local),
                RegUpdate {
                    seq: f.seq,
                    fact: &f,
                    ttl_ms: Some(1_000),
                    deadline: Some(if local == 0 { 500 } else { 10_000 }),
                    is_retract: false,
                    max_live: 1,
                },
            );
        }
        assert!(regs.expire(&key(0), 500));
        assert!(regs.expire(&key(1), 10_000));
        // Churn key 0 so stale entries with early deadlines sit in the heap, then leave key 0
        // live; the only valid tombstone is key 1 (deadline 10_000).
        let mut next_seq = seq;
        for extra in 0..100u64 {
            next_seq += 1;
            let f = fact(0, next_seq, "revive");
            regs.store(
                key(0),
                RegUpdate {
                    seq: f.seq,
                    fact: &f,
                    ttl_ms: Some(1_000),
                    deadline: Some(600 + extra),
                    is_retract: false,
                    max_live: 1,
                },
            );
            assert!(regs.expire(&key(0), 600 + extra));
        }
        next_seq += 1;
        let live_again = fact(0, next_seq, "live-again");
        assert_eq!(
            regs.store(
                key(0),
                RegUpdate {
                    seq: live_again.seq,
                    fact: &live_again,
                    ttl_ms: Some(1_000),
                    deadline: Some(20_000),
                    is_retract: false,
                    max_live: 1,
                },
            ),
            FactOutcome::Stored
        );
        assert_eq!(regs.live_len(), 1);
        assert!(regs.map.contains_key(&key(0)));
        assert!(regs.map.contains_key(&key(1)));
        // A new insert exceeds 2 * max_live and trims the earliest valid tombstone (key 1);
        // stale key 0 entries have earlier deadlines and must be skipped, not evicted as live.
        next_seq += 1;
        let extra = fact(2, next_seq, "new");
        regs.store(
            key(2),
            RegUpdate {
                seq: extra.seq,
                fact: &extra,
                ttl_ms: Some(1_000),
                deadline: Some(1_500),
                is_retract: false,
                max_live: 1,
            },
        );
        assert!(
            !regs.map.contains_key(&key(1)),
            "key 1 is the earliest valid tombstone"
        );
        assert!(regs.map.contains_key(&key(0)));
        assert!(regs.is_live(&key(0)));
        assert_eq!(regs.live_len(), 2);
    }

    struct BoundLookup {
        scope: Scope,
        node: NodeKey,
    }

    impl ScopeLookup for BoundLookup {
        fn node_scope(&self, node: NodeKey) -> Option<Scope> {
            (node == self.node).then_some(self.scope)
        }

        fn was_recent_doc(&self, _doc: Option<u64>, _pinned: Scope) -> bool {
            false
        }

        fn bind(&self, subject: &Subject, pinned: Scope) -> BindInfo {
            if pinned == self.scope && *subject == Subject::Node(self.node) {
                BindInfo {
                    quality: BindQuality::Unique,
                    generation: BindGen(1),
                }
            } else {
                BindInfo::UNBOUND
            }
        }

        fn privacy(&self, _subject: &Subject) -> PrivacyClass {
            PrivacyClass::Normal
        }

        fn has_register(&self, _subject: &Subject, _group: GroupCode) -> bool {
            false
        }
    }

    #[test]
    fn process_fact_fails_closed_for_a_quarantined_identity() {
        let desc = first_party_descriptor(
            "s",
            SourceClass::Secondary,
            crate::descriptor::AnchorKinds::ALL,
        );
        let id = first_party_identity("s", "exe");
        let req = GrantRequest {
            class: SourceClass::Secondary,
            tier: gorca_model::sem::TrustTier::T2FirstParty,
            ..GrantRequest::default()
        };
        let grant = GrantPolicy::default().grant(&desc, &req, true);
        assert!(grant.is_some(), "secondary T2 request is within policy");
        let Some(grant) = grant else {
            return;
        };
        let mut rt = SourceRuntime::new(RuntimeConfig::default());
        let sid = rt.register_source(desc, id);
        assert!(sid.is_ok(), "source registration");
        let Ok(sid) = sid else {
            return;
        };
        let scope = Scope {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            doc: Some(1),
            site: Some(1),
            tab: Some(1),
        };
        let mut out = Vec::new();
        assert!(rt.attach(sid, scope, grant, 0, &mut out).is_ok());
        let node = node_key(1);
        let lookup = BoundLookup { scope, node };
        let fact = |seq: u64, name: &str| Fact {
            subject: Subject::Node(node),
            group: Group::Name.group_code(),
            value: FactValue::Value(PropValue::Name(Arc::from(name))),
            seq: SrcSeq(seq),
            conf: Confidence::from_p_milli(950),
            basis: Basis::None,
            ttl_ms: None,
        };
        out.clear();
        assert_eq!(
            rt.process_fact(sid, scope, fact(1, "live"), &lookup, 10, &mut out),
            FactOutcome::Stored
        );
        assert!(!out.is_empty());

        for t in 0..3u64 {
            let mut q = Vec::new();
            assert!(rt.violation(sid, scope, 100 + t, &mut q).is_ok());
        }
        assert_eq!(rt.state_of(sid, scope), Some(SourceState::Quarantined));
        // Simulate a stale coarse cache: the book state must still fail closed.
        if let Some(att) = rt.attachments.get_mut(&(sid, scope)) {
            att.last_coarse = Some(1);
        }
        let mut late = Vec::new();
        assert_eq!(
            rt.process_fact(sid, scope, fact(2, "late"), &lookup, 200, &mut late),
            FactOutcome::Dropped
        );
        assert!(late.is_empty(), "a quarantined identity admits nothing");
        assert_eq!(rt.state_of(sid, scope), Some(SourceState::Quarantined));
    }

    #[test]
    fn slice_budget_is_clamped_to_the_hard_cap() {
        let rt = SourceRuntime::new(RuntimeConfig {
            slice_micros: 1_000_000,
            ..RuntimeConfig::default()
        });
        assert_eq!(
            rt.slice_micros_for(SliceBudget::new(1_000_000, 1)),
            MAX_SLICE_MICROS
        );
        assert_eq!(rt.slice_micros_for(SliceBudget::new(10, 1)), 10);
        let rt0 = SourceRuntime::new(RuntimeConfig {
            slice_micros: 0,
            ..RuntimeConfig::default()
        });
        assert_eq!(rt0.slice_micros_for(SliceBudget::new(50, 1)), 1);
        const { assert!(MAX_ROUND_MICROS > 0) };
    }
}
