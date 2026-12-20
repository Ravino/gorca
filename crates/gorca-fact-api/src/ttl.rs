// SPDX-License-Identifier: GPL-3.0-or-later
//! TTL policy, freshness (decay) and the hierarchical timer wheel (ADR-0024 section 2.4).
//!
//! The wheel is deterministic and clock-free: callers pass the current time in milliseconds.
//! Entries are placed by their absolute deadline; advancing past several levels of buckets
//! cascades still-future entries to lower levels, and a jump wider than a level drains that
//! level in one pass (its entries are provably due). Cancellation is lazy: the caller validates
//! a popped key against its current state (a rescheduled register has a newer deadline).
//!
//! TTLs are a lifecycle input to `FUSE`, never a timer inside it: expiry makes the node dirty,
//! and the validity filter then reports `expired`.

use gorca_model::sem::SourceClass;

/// Slots per wheel level (a power of two so the slot is a bit field of the deadline).
const SLOTS_PER_LEVEL: usize = 64;
const SLOT_BITS: u32 = 6;
const LEVELS: usize = 6;

/// Default TTL of an Inferred or Annotation fact (ADR-0024 section 2.4: 5 minutes).
pub const DEFAULT_INFERRED_TTL_MS: u32 = 300_000;
/// Default TTL of an Inferred or Annotation fact when none is supplied (5 minutes).
pub const DEFAULT_ANNOTATION_TTL_MS: u32 = 300_000;

/// A deterministic TTL policy. Fixed defaults now; later adaptive-TTL models (vision report
/// section 4.2) plug in behind the same `resolve` call.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TtlPolicy {
    /// Default when an Inferred fact carries no TTL.
    pub inferred_default_ms: u32,
    /// Default when an Annotation fact carries no TTL.
    pub annotation_default_ms: u32,
    /// Optional hard ceiling applied to every TTL; `None` keeps the source's `u32` value.
    pub max_ms: Option<u32>,
}

impl Default for TtlPolicy {
    fn default() -> TtlPolicy {
        TtlPolicy {
            inferred_default_ms: DEFAULT_INFERRED_TTL_MS,
            annotation_default_ms: DEFAULT_ANNOTATION_TTL_MS,
            max_ms: None,
        }
    }
}

impl TtlPolicy {
    /// Resolve the TTL the writer stores: Inferred and Annotation facts default to five minutes,
    /// Secondary keeps its optional TTL and Primary never arrives through this runtime. A
    /// `Retract` needs no TTL.
    pub fn resolve(&self, class: SourceClass, ttl_ms: Option<u32>, retract: bool) -> Option<u32> {
        let resolved = match ttl_ms {
            Some(t) => Some(t),
            None if retract => None,
            None => match class {
                SourceClass::Inferred => Some(self.inferred_default_ms),
                SourceClass::Annotation => Some(self.annotation_default_ms),
                SourceClass::Primary | SourceClass::Secondary => None,
            },
        };
        match (resolved, self.max_ms) {
            (Some(t), Some(max)) => Some(t.min(max)),
            (other, _) => other,
        }
    }
}

/// How fresh a fact is at `now_ms`: linear decay from 1000 at admission to 0 at expiry.
/// Deterministic and integer: a projection for diagnostics and later survival models, never a
/// ranking input (FS-4).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Freshness {
    pub admitted_ms: u64,
    pub ttl_ms: u32,
}

impl Freshness {
    #[must_use]
    pub const fn new(admitted_ms: u64, ttl_ms: u32) -> Freshness {
        Freshness {
            admitted_ms,
            ttl_ms,
        }
    }

    /// Milliseconds until expiry (0 once expired).
    #[must_use]
    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        self.expires_ms().saturating_sub(now_ms)
    }

    #[must_use]
    pub fn expires_ms(&self) -> u64 {
        self.admitted_ms.saturating_add(u64::from(self.ttl_ms))
    }

    #[must_use]
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_ms()
    }

    /// Remaining freshness in per-mille of the TTL (1000 at admission, 0 at expiry).
    #[must_use]
    pub fn remaining_milli(&self, now_ms: u64) -> u16 {
        if self.ttl_ms == 0 {
            return 0;
        }
        let total = u64::from(self.ttl_ms);
        let remaining = self.remaining_ms(now_ms).min(total);
        let milli = remaining.saturating_mul(1000) / total;
        u16::try_from(milli.min(1000)).unwrap_or(1000)
    }
}

#[allow(clippy::cast_possible_truncation)] // LEVELS is 6 and fits trivially in u32
const fn shift_of(level: usize) -> u32 {
    SLOT_BITS * (level as u32)
}

/// Span covered by one slot of a level (`64^level` ms).
const fn width_of(level: usize) -> u64 {
    1u64 << shift_of(level)
}

/// Span covered by a whole level (`64^(level + 1)` ms).
#[allow(clippy::cast_possible_truncation)] // LEVELS is 6 and fits trivially in u32
const fn span_of(level: usize) -> u64 {
    1u64 << (SLOT_BITS * (level as u32 + 1))
}

fn level_for(delta: u64) -> usize {
    for level in 0..LEVELS - 1 {
        if delta < span_of(level) {
            return level;
        }
    }
    LEVELS - 1
}

fn slot_of(deadline: u64, level: usize) -> usize {
    usize::try_from((deadline >> shift_of(level)) % (SLOTS_PER_LEVEL as u64)).unwrap_or(0)
}

/// A small hierarchical timer wheel: 6 levels x 64 slots, millisecond resolution, covering
/// 2^36 ms (over two years) directly; later deadlines live in the last level and re-arm.
#[derive(Debug)]
pub struct TimerWheel<K> {
    buckets: Vec<Vec<(u64, K)>>,
    cursors: [u64; LEVELS],
    immediate: Vec<(u64, K)>,
    now_ms: u64,
    len: usize,
}

impl<K> Default for TimerWheel<K> {
    fn default() -> TimerWheel<K> {
        TimerWheel::new()
    }
}

impl<K> TimerWheel<K> {
    #[must_use]
    pub fn new() -> TimerWheel<K> {
        let mut buckets = Vec::with_capacity(LEVELS * SLOTS_PER_LEVEL);
        for _ in 0..LEVELS * SLOTS_PER_LEVEL {
            buckets.push(Vec::new());
        }
        TimerWheel {
            buckets,
            cursors: [0; LEVELS],
            immediate: Vec::new(),
            now_ms: 0,
            len: 0,
        }
    }

    /// Number of entries currently held (including stale entries the caller has not validated).
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub const fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// Schedule `key` at an absolute `deadline_ms`. Deadlines at or before the current time fire
    /// on the next `advance`, including an advance at the same timestamp.
    pub fn schedule(&mut self, deadline_ms: u64, key: K) {
        self.len += 1;
        if deadline_ms <= self.now_ms {
            self.immediate.push((deadline_ms, key));
            return;
        }
        let delta = deadline_ms - self.now_ms;
        let level = level_for(delta);
        let idx = level * SLOTS_PER_LEVEL + slot_of(deadline_ms, level);
        if let Some(bucket) = self.buckets.get_mut(idx) {
            bucket.push((deadline_ms, key));
        }
    }

    /// Drain entries due at `new_ms`, invoking `f(deadline_ms, key)` for each. Entries that are
    /// still in the future are re-armed. Time never goes backwards: an earlier `new_ms` is a
    /// no-op (and fires nothing).
    pub fn advance<F: FnMut(u64, K)>(&mut self, new_ms: u64, mut f: F) {
        if new_ms < self.now_ms {
            return;
        }
        let old_ms = self.now_ms;
        let delta = new_ms.saturating_sub(old_ms);
        let immediate = std::mem::take(&mut self.immediate);
        self.len = self.len.saturating_sub(immediate.len());
        for (deadline, key) in immediate {
            f(deadline, key);
        }
        self.now_ms = new_ms;
        for level in (0..LEVELS).rev() {
            let span = span_of(level);
            if delta >= span {
                self.drain_level(level, new_ms, &mut f);
            } else {
                let width = width_of(level);
                let new_idx = new_ms / width;
                let cursor = self.cursors.get(level).copied().unwrap_or(0);
                if cursor > new_idx {
                    continue;
                }
                let mut idx = cursor;
                while idx <= new_idx {
                    let slot = usize::try_from(idx % (SLOTS_PER_LEVEL as u64)).unwrap_or(0);
                    let bidx = level * SLOTS_PER_LEVEL + slot;
                    let bucket = std::mem::take(&mut self.buckets[bidx]);
                    self.len = self.len.saturating_sub(bucket.len());
                    let mut future = Vec::new();
                    for (deadline, key) in bucket {
                        if deadline <= new_ms {
                            f(deadline, key);
                        } else {
                            future.push((deadline, key));
                        }
                    }
                    for (deadline, key) in future {
                        self.schedule(deadline, key);
                    }
                    idx = idx.saturating_add(1);
                }
                if let Some(c) = self.cursors.get_mut(level) {
                    *c = new_idx.saturating_add(1);
                }
            }
        }
    }

    fn drain_level<F: FnMut(u64, K)>(&mut self, level: usize, new_ms: u64, f: &mut F) {
        let mut taken = Vec::new();
        for slot in 0..SLOTS_PER_LEVEL {
            let idx = level * SLOTS_PER_LEVEL + slot;
            let bucket = std::mem::take(&mut self.buckets[idx]);
            taken.extend(bucket);
        }
        self.len = self.len.saturating_sub(taken.len());
        for (deadline, key) in taken {
            if deadline <= new_ms {
                f(deadline, key);
            } else {
                self.schedule(deadline, key);
            }
        }
        let width = width_of(level);
        let new_idx = new_ms / width;
        if let Some(c) = self.cursors.get_mut(level) {
            *c = new_idx.saturating_add(1);
        }
    }

    /// Forget every entry (pure wheel compaction; callers rebuild from live state).
    pub fn clear(&mut self) {
        for bucket in &mut self.buckets {
            bucket.clear();
        }
        self.immediate.clear();
        self.len = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_expires_in_deadline_order() {
        let mut w: TimerWheel<&'static str> = TimerWheel::new();
        w.schedule(100, "b");
        w.schedule(50, "a");
        w.schedule(1000, "c");
        assert_eq!(w.len(), 3);
        let mut got = Vec::new();
        w.advance(100, |d, k| got.push((d, k)));
        got.sort_unstable();
        assert_eq!(got, vec![(50, "a"), (100, "b")]);
        assert_eq!(w.len(), 1);
        w.advance(999, |d, k| got.push((d, k)));
        assert_eq!(got.len(), 2);
        w.advance(1000, |d, k| got.push((d, k)));
        assert_eq!(got.last(), Some(&(1000, "c")));
        assert!(w.is_empty());
    }

    #[test]
    fn wheel_handles_large_jumps_and_far_deadlines() {
        let mut w: TimerWheel<u32> = TimerWheel::new();
        // One entry at each scale, then a jump beyond everything.
        for (i, d) in [10u64, 100, 5_000, 100_000, 10_000_000, 1_000_000_000]
            .into_iter()
            .enumerate()
        {
            w.schedule(d, u32::try_from(i).unwrap_or(0));
        }
        let mut got = Vec::new();
        w.advance(1_000_000_001, |d, k| got.push((d, k)));
        got.sort_unstable();
        assert_eq!(got.len(), 6);
        assert!(w.is_empty());

        // A far entry survives an intermediate jump and fires later.
        w.schedule(100_000_000_000, 99);
        let mut seen = Vec::new();
        w.advance(1_000_000_002, |_, k| seen.push(k));
        assert!(seen.is_empty());
        w.advance(100_000_000_000, |_, k| seen.push(k));
        assert_eq!(seen, vec![99]);
    }

    #[test]
    fn wheel_fires_immediate_deadlines_on_same_ms_advance() {
        let mut w: TimerWheel<u8> = TimerWheel::new();
        w.advance(10, |_, _| {});
        w.schedule(10, 1);
        let mut got = Vec::new();
        w.advance(10, |d, k| got.push((d, k)));
        assert_eq!(got, vec![(10, 1)]);
        w.advance(5, |d, k| got.push((d, k)));
        assert_eq!(got.len(), 1, "time never goes backwards");
    }

    #[test]
    fn entry_due_inside_a_wide_slot_is_cascaded_not_missed() {
        let mut w: TimerWheel<u64> = TimerWheel::new();
        // Level 2 slot width is 4096 ms; 100_000 lands in a wide level-3 bucket.
        w.schedule(100_000, 7);
        let mut got = Vec::new();
        w.advance(99_999, |d, k| got.push((d, k)));
        assert!(got.is_empty());
        w.advance(100_000, |d, k| got.push((d, k)));
        assert_eq!(got, vec![(100_000, 7)]);
    }

    #[test]
    fn ttl_policy_defaults_and_caps() {
        let p = TtlPolicy::default();
        assert_eq!(
            p.resolve(SourceClass::Inferred, None, false),
            Some(DEFAULT_INFERRED_TTL_MS)
        );
        assert_eq!(
            p.resolve(SourceClass::Annotation, None, false),
            Some(DEFAULT_ANNOTATION_TTL_MS)
        );
        assert_eq!(p.resolve(SourceClass::Secondary, None, false), None);
        assert_eq!(p.resolve(SourceClass::Secondary, Some(9), false), Some(9));
        assert_eq!(p.resolve(SourceClass::Inferred, Some(9), true), Some(9));
        assert_eq!(p.resolve(SourceClass::Inferred, None, true), None);
        let capped = TtlPolicy {
            max_ms: Some(100),
            ..TtlPolicy::default()
        };
        assert_eq!(
            capped.resolve(SourceClass::Inferred, Some(1000), false),
            Some(100)
        );
    }

    #[test]
    fn freshness_decays_linearly() {
        let f = Freshness::new(1_000, 4_000);
        assert_eq!(f.remaining_milli(1_000), 1_000);
        assert_eq!(f.remaining_milli(3_000), 500);
        assert_eq!(f.remaining_milli(5_000), 0);
        assert!(f.is_expired(5_000));
        assert!(!f.is_expired(4_999));
        assert_eq!(f.remaining_ms(9_000), 0);
    }
}
