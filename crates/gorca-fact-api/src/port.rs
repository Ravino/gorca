// SPDX-License-Identifier: GPL-3.0-or-later
//! `FactPort`: one per (source, writer), with a per-(source, scope) coalescing map, token bucket
//! and port cap (ADR-0024 section 2.6, M-11).
//!
//! `offer` never awaits and never performs IO: it takes a short critical section, keeps the
//! highest sequence number for each `(subject, group)` (lossless by Lemma 1), applies the token
//! bucket and the entry cap, and returns immediately. Reaching the bucket or the cap raises an
//! overload flag that the runtime turns into `SourceEvent::RateExceeded` (never a loss of a
//! queued fact: the map is bounded and the rest is refused, not evicted).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::hash::FastMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gorca_model::fact::{Fact, SourceId, Subject};
use gorca_model::sem::GroupCode;

use crate::admit::{RejectReason, Scope};
use crate::grant::TokenBucket;
use crate::router::WriterKey;

/// A coalescing key inside one scope: `(subject, group)`.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct CoalesceKey {
    subject: Subject,
    group: GroupCode,
}

impl CoalesceKey {
    fn of(fact: &Fact) -> CoalesceKey {
        CoalesceKey {
            subject: fact.subject.clone(),
            group: fact.group,
        }
    }
}

/// Per-scope port counters (all bounded scalars; no content).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PortStats {
    /// Every `offer` call for this scope.
    pub offers: u64,
    /// Inserted into the coalescing map as a new key.
    pub accepted: u64,
    /// Replaced an older sequence in the coalescing map, or was a duplicate.
    pub coalesced: u64,
    /// Older sequence than the pending one: dropped (the map keeps the highest).
    pub superseded: u64,
    /// Same sequence and same fact: deduplicated.
    pub duplicates: u64,
    /// Refused because the token bucket was empty or the map was at its cap.
    pub throttled: u64,
    /// Refused because the port/scope was closed.
    pub rejected_closed: u64,
    /// Same sequence with a different fact (`seq-collision`).
    pub seq_collisions: u64,
    /// Facts handed to the runtime by `drain`.
    pub drained: u64,
    /// Pending facts dropped when the port closed (mask, quarantine, revocation, detach).
    pub dropped_on_close: u64,
}

impl PortStats {
    /// Add two snapshots (used to aggregate a source's scopes and ports).
    #[must_use]
    pub fn add_port_stats(mut self, other: PortStats) -> PortStats {
        self.offers += other.offers;
        self.accepted += other.accepted;
        self.coalesced += other.coalesced;
        self.superseded += other.superseded;
        self.duplicates += other.duplicates;
        self.throttled += other.throttled;
        self.rejected_closed += other.rejected_closed;
        self.seq_collisions += other.seq_collisions;
        self.drained += other.drained;
        self.dropped_on_close += other.dropped_on_close;
        self
    }
}

/// Asynchronous signals raised by offers made directly on a producer-held handle.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PortSignals {
    /// The bucket or the cap was hit since the last take.
    pub overloaded: bool,
    /// Same-sequence-different-fact occurrences since the last take.
    pub collisions: u32,
}

impl PortSignals {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.overloaded && self.collisions == 0
    }
}

/// Result of one `offer` (ADR-0024 section 2.6).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OfferOutcome {
    /// Inserted as a new pending entry.
    Accepted,
    /// Merged into an existing entry (newest sequence kept; duplicates and older dropped).
    Coalesced,
    /// Refused: the bucket is empty or the map is at its cap. The state machine moves the
    /// (source, scope) to `Throttled`.
    Throttled,
    /// Refused with a contract reason.
    Rejected(RejectReason),
}

#[derive(Debug)]
struct Pending {
    map: FastMap<CoalesceKey, Fact>,
    keys: Vec<CoalesceKey>,
}

impl Pending {
    fn new() -> Pending {
        Pending {
            map: FastMap::default(),
            keys: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// A closed map moved out of the hot path; `sweep_dead` releases it in bounded chunks so a
/// close/revoke does not walk a large pending map synchronously.
#[derive(Debug)]
struct DeadMap {
    map: FastMap<CoalesceKey, Fact>,
    keys: Vec<CoalesceKey>,
}

#[derive(Debug)]
struct ScopePort {
    pending: Pending,
    bucket: TokenBucket,
    max_entries: u32,
    open: bool,
    stats: PortStats,
    overload_pending: bool,
    collision_pending: u32,
    /// True while this scope is in `PortInner::pending_order`.
    queued: bool,
}

impl ScopePort {
    fn new(rate: TokenBucket, max_entries: u32) -> ScopePort {
        ScopePort {
            pending: Pending::new(),
            bucket: rate,
            max_entries: max_entries.max(1),
            open: false,
            stats: PortStats::default(),
            overload_pending: false,
            collision_pending: 0,
            queued: false,
        }
    }

    fn signal_overload(&mut self) {
        self.stats.throttled += 1;
        self.overload_pending = true;
    }

    fn has_signals(&self) -> bool {
        self.overload_pending || self.collision_pending != 0
    }
}

fn drain_scope(sp: &mut ScopePort, out: &mut Vec<Fact>) {
    sp.pending.keys.clear();
    let n = u64::try_from(sp.pending.map.len()).unwrap_or(u64::MAX);
    sp.stats.drained = sp.stats.drained.saturating_add(n);
    out.extend(sp.pending.map.drain().map(|(_, f)| f));
    if out.len() > 1 {
        out.sort_by_key(|f| f.seq);
    }
}

#[derive(Debug)]
struct PortInner {
    source: SourceId,
    writer: WriterKey,
    scopes: FastMap<Scope, ScopePort>,
    /// Scopes with pending facts, in the order they first became pending (FIFO per port so a
    /// continuously refilling scope cannot starve its siblings).
    pending_order: VecDeque<Scope>,
    dead: VecDeque<DeadMap>,
    orphan_rejected: u64,
    /// Number of scopes with an unconsumed overload or collision signal.
    signal_scopes: usize,
    /// Number of scopes queued in `pending_order` with pending facts.
    queued_scopes: usize,
}

/// Producer-facing handle of one (source, writer) port. Cloning shares the port; `offer` is
/// non-blocking with respect to IO and async executors.
#[derive(Clone, Debug)]
pub struct FactPort {
    inner: Arc<Mutex<PortInner>>,
    /// Lock-free mirror of whether any scope holds an unconsumed overload or collision signal.
    signals: Arc<AtomicBool>,
    /// Lock-free mirror of whether any scope has pending facts.
    pending_any: Arc<AtomicBool>,
}

impl FactPort {
    pub fn new(source: SourceId, writer: WriterKey) -> FactPort {
        FactPort {
            inner: Arc::new(Mutex::new(PortInner {
                source,
                writer,
                scopes: FastMap::default(),
                pending_order: VecDeque::new(),
                dead: VecDeque::new(),
                orphan_rejected: 0,
                signal_scopes: 0,
                queued_scopes: 0,
            })),
            signals: Arc::new(AtomicBool::new(false)),
            pending_any: Arc::new(AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn source(&self) -> SourceId {
        self.lock().source
    }

    #[must_use]
    pub fn writer(&self) -> WriterKey {
        self.lock().writer
    }

    fn lock(&self) -> MutexGuard<'_, PortInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Configure one scope of this port from its grant (called by the runtime on attach). The
    /// port starts closed; `open` is called by the state-machine effects.
    pub fn configure(&self, scope: Scope, rate: TokenBucket, max_entries: u32) {
        let mut inner = self.lock();
        if let Some(sp) = inner.scopes.get_mut(&scope) {
            sp.max_entries = max_entries.max(1);
            sp.bucket = rate;
        } else {
            inner
                .scopes
                .insert(scope, ScopePort::new(rate, max_entries));
        }
    }

    /// Open the scope port (state became `Active` or `Throttled`).
    pub fn open(&self, scope: Scope) {
        if let Some(sp) = self.lock().scopes.get_mut(&scope) {
            sp.open = true;
        }
    }

    /// Close the scope port and move its pending map out of the synchronous path.
    pub fn close(&self, scope: Scope) {
        let mut inner = self.lock();
        Self::close_locked(&mut inner, scope);
        self.pending_any
            .store(inner.queued_scopes != 0, Ordering::Release);
    }

    /// Remove one scope from this port (its attachment was purged or forgotten).
    pub fn remove_scope(&self, scope: Scope) {
        let mut inner = self.lock();
        let had_signals = inner.scopes.get(&scope).is_some_and(ScopePort::has_signals);
        Self::close_locked(&mut inner, scope);
        inner.scopes.remove(&scope);
        if had_signals {
            inner.signal_scopes = inner.signal_scopes.saturating_sub(1);
            self.signals
                .store(inner.signal_scopes != 0, Ordering::Release);
        }
        self.pending_any
            .store(inner.queued_scopes != 0, Ordering::Release);
    }

    fn close_locked(inner: &mut PortInner, scope: Scope) {
        let PortInner {
            scopes,
            dead,
            queued_scopes,
            ..
        } = inner;
        let Some(sp) = scopes.get_mut(&scope) else {
            return;
        };
        sp.open = false;
        if sp.queued {
            sp.queued = false;
            *queued_scopes = queued_scopes.saturating_sub(1);
        }
        if !sp.pending.is_empty() {
            let map = std::mem::take(&mut sp.pending.map);
            let keys = std::mem::take(&mut sp.pending.keys);
            let n = u64::try_from(map.len()).unwrap_or(u64::MAX);
            sp.stats.dropped_on_close = sp.stats.dropped_on_close.saturating_add(n);
            dead.push_back(DeadMap { map, keys });
        }
    }

    /// Offer one fact from `scope` at `now_ms`. Never awaits, never performs IO.
    pub fn offer(&self, scope: Scope, fact: Fact, now_ms: u64) -> OfferOutcome {
        self.offer_inner(scope, fact, now_ms).0
    }

    /// `offer` plus the scope's accumulated signals in one lock/unlock (the runtime hot path).
    /// When `suppress_overload` is set and the outcome is already `Throttled`, a repeated
    /// overload is absorbed (the scope is already throttled and its quiet timer was set on the
    /// first one) instead of waking the state machine on every flooded offer; collision signals
    /// always come out.
    pub(crate) fn offer_and_take(
        &self,
        scope: Scope,
        fact: Fact,
        now_ms: u64,
        suppress_overload: bool,
    ) -> (OfferOutcome, PortSignals) {
        let mut inner = self.lock();
        let (outcome, signals) =
            Self::offer_locked(&mut inner, scope, fact, now_ms, Some(suppress_overload));
        self.signals
            .store(inner.signal_scopes != 0, Ordering::Release);
        self.pending_any
            .store(inner.queued_scopes != 0, Ordering::Release);
        (outcome, signals)
    }

    fn offer_inner(&self, scope: Scope, fact: Fact, now_ms: u64) -> (OfferOutcome, PortSignals) {
        let mut inner = self.lock();
        let (outcome, signals) = Self::offer_locked(&mut inner, scope, fact, now_ms, None);
        self.signals
            .store(inner.signal_scopes != 0, Ordering::Release);
        self.pending_any
            .store(inner.queued_scopes != 0, Ordering::Release);
        (outcome, signals)
    }

    /// Apply one offer under the port lock. When `take` is `Some(suppress_overload)`, the
    /// scope's accumulated signals are consumed and returned in the same borrow (the runtime
    /// hot path); `None` leaves them pending for a later `take_signals`.
    fn offer_locked(
        inner: &mut PortInner,
        scope: Scope,
        fact: Fact,
        now_ms: u64,
        take: Option<bool>,
    ) -> (OfferOutcome, PortSignals) {
        let PortInner {
            scopes,
            pending_order,
            orphan_rejected,
            signal_scopes,
            queued_scopes,
            ..
        } = inner;
        let Some(sp) = scopes.get_mut(&scope) else {
            *orphan_rejected = orphan_rejected.saturating_add(1);
            return (
                OfferOutcome::Rejected(RejectReason::PortClosed),
                PortSignals::default(),
            );
        };
        sp.stats.offers += 1;
        let outcome = 'offer: {
            if !sp.open {
                sp.stats.rejected_closed += 1;
                break 'offer OfferOutcome::Rejected(RejectReason::PortClosed);
            }
            if !sp.bucket.try_take(now_ms) {
                if !sp.has_signals() {
                    *signal_scopes += 1;
                }
                sp.signal_overload();
                break 'offer OfferOutcome::Throttled;
            }
            let key = CoalesceKey::of(&fact);
            if let Some(old) = sp.pending.map.get_mut(&key) {
                break 'offer match fact.seq.cmp(&old.seq) {
                    std::cmp::Ordering::Greater => {
                        *old = fact;
                        sp.stats.coalesced += 1;
                        OfferOutcome::Coalesced
                    }
                    std::cmp::Ordering::Equal => {
                        if old == &fact {
                            sp.stats.duplicates += 1;
                            sp.stats.coalesced += 1;
                            OfferOutcome::Coalesced
                        } else {
                            sp.stats.seq_collisions += 1;
                            if !sp.has_signals() {
                                *signal_scopes += 1;
                            }
                            sp.collision_pending = sp.collision_pending.saturating_add(1);
                            OfferOutcome::Rejected(RejectReason::SeqCollision)
                        }
                    }
                    std::cmp::Ordering::Less => {
                        sp.stats.superseded += 1;
                        sp.stats.coalesced += 1;
                        OfferOutcome::Coalesced
                    }
                };
            }
            let cap = usize::try_from(sp.max_entries).unwrap_or(usize::MAX);
            if sp.pending.len() >= cap {
                if !sp.has_signals() {
                    *signal_scopes += 1;
                }
                sp.signal_overload();
                break 'offer OfferOutcome::Throttled;
            }
            sp.pending.keys.push(key.clone());
            sp.pending.map.insert(key, fact);
            sp.stats.accepted += 1;
            if !sp.queued {
                sp.queued = true;
                *queued_scopes += 1;
                pending_order.push_back(scope);
            }
            OfferOutcome::Accepted
        };
        let signals = match take {
            None => PortSignals::default(),
            Some(suppress_overload) => {
                let had_signals = sp.has_signals();
                let signals = PortSignals {
                    overloaded: if suppress_overload && outcome == OfferOutcome::Throttled {
                        sp.overload_pending = false;
                        false
                    } else {
                        std::mem::take(&mut sp.overload_pending)
                    },
                    collisions: std::mem::take(&mut sp.collision_pending),
                };
                if had_signals && !sp.has_signals() {
                    *signal_scopes = signal_scopes.saturating_sub(1);
                }
                signals
            }
        };
        (outcome, signals)
    }

    /// True when any scope of this port has an unconsumed overload or collision signal.
    pub(crate) fn has_signals(&self) -> bool {
        self.signals.load(Ordering::Acquire)
    }

    /// True when any scope has pending facts.
    pub(crate) fn has_pending(&self) -> bool {
        self.pending_any.load(Ordering::Acquire)
    }

    /// The next scope in FIFO pending order, without draining it (O(1) amortized; stale
    /// entries from close/remove are discarded lazily).
    pub(crate) fn peek_pending_scope(&self) -> Option<Scope> {
        if !self.pending_any.load(Ordering::Acquire) {
            return None;
        }
        let mut inner = self.lock();
        while let Some(scope) = inner.pending_order.front().copied() {
            let valid = inner
                .scopes
                .get(&scope)
                .is_some_and(|sp| sp.queued && !sp.pending.is_empty());
            if valid {
                return Some(scope);
            }
            inner.pending_order.pop_front();
        }
        None
    }

    /// Pop the next pending scope in FIFO order and drain all its facts into `out`.
    pub(crate) fn drain_next_into(&self, out: &mut Vec<Fact>) -> Option<Scope> {
        out.clear();
        if !self.pending_any.load(Ordering::Acquire) {
            return None;
        }
        let mut inner = self.lock();
        self.drain_next_locked(&mut inner, out)
    }

    fn drain_next_locked(&self, inner: &mut PortInner, out: &mut Vec<Fact>) -> Option<Scope> {
        let PortInner {
            scopes,
            pending_order,
            queued_scopes,
            ..
        } = inner;
        while let Some(scope) = pending_order.pop_front() {
            let Some(sp) = scopes.get_mut(&scope) else {
                continue;
            };
            if sp.queued {
                sp.queued = false;
                *queued_scopes = queued_scopes.saturating_sub(1);
            }
            if sp.pending.is_empty() {
                continue;
            }
            drain_scope(sp, out);
            let any = *queued_scopes != 0;
            self.pending_any.store(any, Ordering::Release);
            return Some(scope);
        }
        self.pending_any.store(false, Ordering::Release);
        None
    }

    /// Drain every pending fact of one scope, ordered by sequence number (the port's own order).
    #[must_use]
    pub fn drain(&self, scope: Scope) -> Vec<Fact> {
        let mut facts = Vec::new();
        self.drain_into(scope, &mut facts);
        facts
    }

    /// Replace `out` with every pending fact of `scope`, ordered by sequence. The map keeps its
    /// table allocation (lazy `drain`) and callers can reuse `out`'s capacity.
    pub(crate) fn drain_into(&self, scope: Scope, out: &mut Vec<Fact>) {
        out.clear();
        let mut inner = self.lock();
        let PortInner {
            scopes,
            pending_order,
            queued_scopes,
            ..
        } = &mut *inner;
        if let Some(sp) = scopes.get_mut(&scope) {
            if sp.queued {
                sp.queued = false;
                *queued_scopes = queued_scopes.saturating_sub(1);
            }
            if !sp.pending.is_empty() {
                drain_scope(sp, out);
            }
        }
        pending_order.retain(|s| *s != scope);
        let any = *queued_scopes != 0;
        self.pending_any.store(any, Ordering::Release);
    }

    /// Pending entries of a scope.
    #[must_use]
    pub fn pending_len(&self, scope: Scope) -> usize {
        self.lock()
            .scopes
            .get(&scope)
            .map_or(0, |sp| sp.pending.len())
    }

    /// Pending entries across all scopes of this port.
    #[must_use]
    pub fn pending_total(&self) -> usize {
        self.lock().scopes.values().map(|sp| sp.pending.len()).sum()
    }

    /// Scopes configured on this port that have pending entries, sorted.
    #[must_use]
    pub fn pending_scopes(&self) -> Vec<Scope> {
        let inner = self.lock();
        let mut v: Vec<Scope> = inner
            .scopes
            .iter()
            .filter(|(_, sp)| !sp.pending.is_empty())
            .map(|(s, _)| *s)
            .collect();
        v.sort();
        v
    }

    /// How many scopes are configured on this port.
    #[must_use]
    pub fn scope_count(&self) -> usize {
        self.lock().scopes.len()
    }

    #[must_use]
    pub fn is_open(&self, scope: Scope) -> bool {
        self.lock().scopes.get(&scope).is_some_and(|sp| sp.open)
    }

    /// Consume the overload/collision signals of one scope.
    pub fn take_signals(&self, scope: Scope) -> PortSignals {
        let mut inner = self.lock();
        let PortInner {
            scopes,
            signal_scopes,
            ..
        } = &mut *inner;
        let Some(sp) = scopes.get_mut(&scope) else {
            return PortSignals::default();
        };
        let had_signals = sp.has_signals();
        let signals = PortSignals {
            overloaded: std::mem::take(&mut sp.overload_pending),
            collisions: std::mem::take(&mut sp.collision_pending),
        };
        if had_signals && !sp.has_signals() {
            *signal_scopes = signal_scopes.saturating_sub(1);
        }
        self.signals.store(*signal_scopes != 0, Ordering::Release);
        signals
    }

    /// Consume signals of every scope that has any.
    #[must_use]
    pub fn take_all_signals(&self) -> Vec<(Scope, PortSignals)> {
        let mut inner = self.lock();
        let mut out = Vec::new();
        for (scope, sp) in &mut inner.scopes {
            if sp.has_signals() {
                out.push((
                    *scope,
                    PortSignals {
                        overloaded: std::mem::take(&mut sp.overload_pending),
                        collisions: std::mem::take(&mut sp.collision_pending),
                    },
                ));
            }
        }
        out.sort_by_key(|(s, _)| *s);
        inner.signal_scopes = 0;
        self.signals.store(false, Ordering::Release);
        out
    }

    /// Rejections while the scope was not configured on this port.
    #[must_use]
    pub fn orphan_rejected(&self) -> u64 {
        self.lock().orphan_rejected
    }

    /// The stats of one configured scope.
    #[must_use]
    pub fn stats(&self, scope: Scope) -> Option<PortStats> {
        self.lock().scopes.get(&scope).map(|sp| sp.stats)
    }

    /// The stats of every configured scope, sorted by scope.
    #[must_use]
    pub fn all_stats(&self) -> Vec<(Scope, PortStats)> {
        let inner = self.lock();
        let mut v: Vec<(Scope, PortStats)> =
            inner.scopes.iter().map(|(s, sp)| (*s, sp.stats)).collect();
        v.sort_by_key(|(s, _)| *s);
        v
    }

    /// Sum of every configured scope's stats.
    #[must_use]
    pub fn total_stats(&self) -> PortStats {
        self.lock()
            .scopes
            .values()
            .fold(PortStats::default(), |acc, sp| acc.add_port_stats(sp.stats))
    }

    /// Release at most `max_entries` of the closed maps in bounded chunks. Returns how many
    /// entries were released.
    pub fn sweep_dead(&self, max_entries: usize) -> usize {
        let mut inner = self.lock();
        let mut released = 0usize;
        while released < max_entries {
            let Some(front) = inner.dead.front_mut() else {
                break;
            };
            let Some(key) = front.keys.pop() else {
                inner.dead.pop_front();
                continue;
            };
            if front.map.remove(&key).is_some() {
                released += 1;
            }
        }
        while inner.dead.front().is_some_and(|d| d.keys.is_empty()) {
            inner.dead.pop_front();
        }
        released
    }

    /// Number of pending dead-map entries waiting for `sweep_dead`.
    #[must_use]
    pub fn dead_entries(&self) -> usize {
        self.lock().dead.iter().map(|d| d.map.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gorca_model::fact::{Basis, Confidence, FactValue, PropValue, SrcSeq};
    use gorca_model::ids::{AppId, ConnectorId};
    use gorca_model::sem::Group;

    use super::*;
    use crate::admit::Scope;

    fn scope(n: u32) -> Scope {
        Scope {
            app: AppId {
                connector: ConnectorId(1),
                serial: n,
            },
            doc: Some(u64::from(n)),
            site: Some(u64::from(n)),
            tab: Some(u64::from(n)),
        }
    }

    fn fact(seq: u64, name: &str) -> Fact {
        Fact {
            subject: Subject::Node(gorca_model::ids::NodeKey {
                app: AppId {
                    connector: ConnectorId(1),
                    serial: 1,
                },
                local: gorca_model::ids::LocalId(7),
            }),
            group: Group::Name.group_code(),
            value: FactValue::Value(PropValue::Name(Arc::from(name))),
            seq: SrcSeq(seq),
            conf: Confidence::from_p_milli(950),
            basis: Basis::None,
            ttl_ms: None,
        }
    }

    fn port(scope: Scope, cap: u32) -> FactPort {
        let p = FactPort::new(
            SourceId {
                slot: 1,
                generation: 0,
            },
            WriterKey::of(scope),
        );
        p.configure(scope, TokenBucket::new(100, 100), cap);
        p.open(scope);
        p
    }

    #[test]
    fn pending_mirror_tracks_offer_drain_close_and_multiple_scopes() {
        let a = scope(1);
        let b = scope(2);
        let p = FactPort::new(
            SourceId {
                slot: 1,
                generation: 0,
            },
            WriterKey::of(a),
        );
        p.configure(a, TokenBucket::new(100, 100), 8);
        p.configure(b, TokenBucket::new(100, 100), 8);
        p.open(a);
        p.open(b);
        assert!(!p.has_pending());
        assert_eq!(p.offer(a, fact(1, "a"), 0), OfferOutcome::Accepted);
        assert!(p.has_pending());
        assert_eq!(p.offer(b, fact(1, "b"), 0), OfferOutcome::Accepted);
        let mut out = Vec::new();
        assert_eq!(p.drain_next_into(&mut out), Some(a));
        assert_eq!(out.len(), 1);
        assert!(p.has_pending());
        assert_eq!(p.drain_next_into(&mut out), Some(b));
        assert_eq!(out.len(), 1);
        assert!(!p.has_pending());
        assert!(p.drain_next_into(&mut out).is_none());

        assert_eq!(p.offer(a, fact(2, "a2"), 0), OfferOutcome::Accepted);
        assert!(p.has_pending());
        p.close(a);
        assert!(!p.has_pending());
        p.open(a);
        assert_eq!(p.offer(a, fact(3, "a3"), 0), OfferOutcome::Accepted);
        assert!(p.has_pending());
        p.remove_scope(a);
        assert!(!p.has_pending());
    }

    #[test]
    fn signal_mirror_stays_set_while_another_scope_still_has_a_signal() {
        let a = scope(1);
        let b = scope(2);
        let p = FactPort::new(
            SourceId {
                slot: 1,
                generation: 0,
            },
            WriterKey::of(a),
        );
        p.configure(a, TokenBucket::new(1, 1), 8);
        p.configure(b, TokenBucket::new(1, 1), 8);
        p.open(a);
        p.open(b);
        assert_eq!(p.offer(a, fact(1, "a"), 0), OfferOutcome::Accepted);
        assert_eq!(p.offer(b, fact(1, "b"), 0), OfferOutcome::Accepted);
        assert_eq!(p.offer(a, fact(2, "a2"), 0), OfferOutcome::Throttled);
        assert_eq!(p.offer(b, fact(2, "b2"), 0), OfferOutcome::Throttled);
        assert!(p.has_signals());
        assert!(p.take_signals(a).overloaded);
        assert!(p.has_signals(), "scope b still holds a signal");
        assert!(p.take_signals(b).overloaded);
        assert!(!p.has_signals());
        // A signal on a scope removed from the port never stays mirrored.
        assert_eq!(p.offer(a, fact(3, "a3"), 1000), OfferOutcome::Coalesced);
        assert_eq!(p.offer(a, fact(4, "a4"), 1000), OfferOutcome::Throttled);
        assert!(p.has_signals());
        p.remove_scope(a);
        assert!(!p.has_signals());
    }

    #[test]
    fn coalesces_to_the_highest_sequence_and_keeps_newest() {
        let s = scope(1);
        let p = port(s, 8);
        assert_eq!(p.offer(s, fact(5, "old"), 0), OfferOutcome::Accepted);
        assert_eq!(p.offer(s, fact(9, "new"), 0), OfferOutcome::Coalesced);
        assert_eq!(p.offer(s, fact(7, "older"), 0), OfferOutcome::Coalesced);
        assert_eq!(p.offer(s, fact(9, "new"), 0), OfferOutcome::Coalesced);
        let out = p.drain(s);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].seq, SrcSeq(9));
        assert!(matches!(&out[0].value, FactValue::Value(PropValue::Name(n)) if &**n == "new"));
        let st = p.stats(s).unwrap_or_default();
        assert_eq!(st.accepted, 1);
        assert_eq!(st.coalesced, 3);
        assert_eq!(st.duplicates, 1);
        assert_eq!(st.superseded, 1);
    }

    #[test]
    fn same_sequence_different_value_is_a_collision() {
        let s = scope(1);
        let p = port(s, 8);
        assert_eq!(p.offer(s, fact(5, "a"), 0), OfferOutcome::Accepted);
        assert_eq!(
            p.offer(s, fact(5, "b"), 0),
            OfferOutcome::Rejected(RejectReason::SeqCollision)
        );
        assert!(p.has_signals());
        let sig = p.take_signals(s);
        assert!(!sig.overloaded);
        assert_eq!(sig.collisions, 1);
        assert!(!p.has_signals());
        assert_eq!(p.stats(s).unwrap_or_default().seq_collisions, 1);
        assert!(p.take_signals(s).is_empty());
    }

    fn fact_for(local: u64, seq: u64, name: &str) -> Fact {
        let mut f = fact(seq, name);
        f.subject = Subject::Node(gorca_model::ids::NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: gorca_model::ids::LocalId(local),
        });
        f
    }

    #[test]
    fn cap_and_bucket_both_throttle_and_never_evict() {
        let s = scope(1);
        let p = port(s, 2);
        // Two distinct keys fill the map.
        assert_eq!(p.offer(s, fact_for(1, 1, "a"), 0), OfferOutcome::Accepted);
        assert_eq!(p.offer(s, fact_for(2, 1, "b"), 0), OfferOutcome::Accepted);
        assert_eq!(p.offer(s, fact_for(3, 2, "c"), 0), OfferOutcome::Throttled);
        assert!(p.has_signals());
        let sig = p.take_signals(s);
        assert!(sig.overloaded);
        assert!(!p.has_signals());
        // At the cap, coalescing an existing key still succeeds.
        assert_eq!(p.offer(s, fact_for(1, 4, "a4"), 0), OfferOutcome::Coalesced);
        assert_eq!(p.drain(s).len(), 2);
        assert!(!p.take_signals(s).overloaded);

        // Exhaust a tiny bucket: capacity 2, one per second.
        let p2 = FactPort::new(
            SourceId {
                slot: 1,
                generation: 0,
            },
            WriterKey::of(s),
        );
        p2.configure(s, TokenBucket::new(2, 1), 8);
        p2.open(s);
        assert_eq!(p2.offer(s, fact_for(1, 1, "a"), 0), OfferOutcome::Accepted);
        assert_eq!(p2.offer(s, fact_for(2, 1, "b"), 0), OfferOutcome::Accepted);
        assert_eq!(p2.offer(s, fact_for(3, 1, "c"), 0), OfferOutcome::Throttled);
        assert!(p2.take_signals(s).overloaded);
        assert_eq!(
            p2.offer(s, fact_for(4, 1, "d"), 1000),
            OfferOutcome::Accepted
        );
    }

    #[test]
    fn closed_port_rejects_and_drops_pending_lazily() {
        let s = scope(1);
        let p = port(s, 100);
        assert_eq!(p.offer(s, fact(1, "a"), 0), OfferOutcome::Accepted);
        p.close(s);
        assert_eq!(
            p.offer(s, fact(2, "b"), 0),
            OfferOutcome::Rejected(RejectReason::PortClosed)
        );
        assert_eq!(p.pending_len(s), 0);
        assert_eq!(p.dead_entries(), 1);
        assert_eq!(p.sweep_dead(10), 1);
        assert_eq!(p.dead_entries(), 0);
        p.open(s);
        assert_eq!(p.offer(s, fact(3, "c"), 0), OfferOutcome::Accepted);
    }

    #[test]
    fn scopes_on_one_port_have_independent_buckets_and_caps() {
        let a = scope(1);
        let b = scope(2);
        let p = FactPort::new(
            SourceId {
                slot: 1,
                generation: 0,
            },
            WriterKey::Doc { app: a.app, doc: 1 },
        );
        p.configure(a, TokenBucket::new(1, 0), 1);
        p.configure(b, TokenBucket::new(1, 0), 1);
        p.open(a);
        p.open(b);
        assert_eq!(p.offer(a, fact(1, "a"), 0), OfferOutcome::Accepted);
        assert_eq!(p.offer(a, fact(2, "a2"), 0), OfferOutcome::Throttled);
        // b is a different scope on the same port: independent.
        assert_eq!(p.offer(b, fact(1, "b"), 0), OfferOutcome::Accepted);
        assert_eq!(p.drain(a).len(), 1);
        assert_eq!(p.drain(b).len(), 1);
    }
}
