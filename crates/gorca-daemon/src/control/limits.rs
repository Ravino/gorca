// SPDX-License-Identifier: GPL-3.0-or-later
//! Rate limits, deadlines and bounds of the Control1 server (ADR-0011 section 2.2).

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Token bucket parameters: `rate` tokens added per second, at most `burst` stored.
#[derive(Copy, Clone, Debug)]
pub struct BucketSpec {
    pub rate: f64,
    pub burst: f64,
}

impl BucketSpec {
    pub const fn new(rate: f64, burst: f64) -> Self {
        Self { rate, burst }
    }
}

/// The ADR-0011 limits; tests may override the buckets to exercise the Busy paths quickly.
#[derive(Clone, Debug)]
pub struct Limits {
    /// All calls: 100/s, burst 200.
    pub all: BucketSpec,
    /// Mutating calls: 20/s, burst 40.
    pub mutate: BucketSpec,
    /// `GetSchema`: 10/s, burst 20.
    pub schema: BucketSpec,
    /// `OpenSpeechViewer`: 1/s, burst 2.
    pub viewer: BucketSpec,
    /// Global bus-daemon credential lookups: 10/s, burst 20.
    pub lookup: BucketSpec,
    /// Method calls in flight.
    pub max_in_flight: usize,
    /// Per-caller and credential cache entries.
    pub cache_cap: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            all: BucketSpec::new(100.0, 200.0),
            mutate: BucketSpec::new(20.0, 40.0),
            schema: BucketSpec::new(10.0, 20.0),
            viewer: BucketSpec::new(1.0, 2.0),
            lookup: BucketSpec::new(10.0, 20.0),
            max_in_flight: 16,
            cache_cap: 512,
        }
    }
}

/// What kind of method a call is, for the per-caller token buckets.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RateClass {
    Read,
    Mutate,
    Schema,
    Viewer,
}

/// Deadline class of a method (ADR-0011 section 2.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DeadlineClass {
    Quick,
    File,
    Diagnostics,
}

impl DeadlineClass {
    pub const fn duration(self) -> Duration {
        match self {
            DeadlineClass::Quick => Duration::from_millis(250),
            DeadlineClass::File => Duration::from_secs(2),
            DeadlineClass::Diagnostics => Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Debug)]
struct TokenBucket {
    tokens: f64,
    last: Instant,
    spec: BucketSpec,
}

impl TokenBucket {
    fn new(spec: BucketSpec, now: Instant) -> Self {
        Self {
            tokens: spec.burst,
            last: now,
            spec,
        }
    }

    /// Refill for `now` and take one token if available.
    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.spec.rate).min(self.spec.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug)]
struct Caller {
    all: TokenBucket,
    mutate: TokenBucket,
    schema: TokenBucket,
    viewer: TokenBucket,
    used: u64,
}

/// Per unique-name token buckets and the global credential lookup bucket.
#[derive(Debug)]
pub struct RateLimiter {
    limits: Limits,
    callers: HashMap<String, Caller>,
    lookup: TokenBucket,
    tick: u64,
}

impl RateLimiter {
    pub fn new(limits: Limits) -> Self {
        let now = Instant::now();
        let lookup = TokenBucket::new(limits.lookup, now);
        Self {
            limits,
            callers: HashMap::new(),
            lookup,
            tick: 0,
        }
    }

    /// Check and consume the buckets of one caller; `false`: over the limit (`Busy`).
    pub fn check(&mut self, name: &str, class: RateClass, now: Instant) -> bool {
        let limits = self.limits.clone();
        if !self.callers.contains_key(name)
            && self.callers.len() >= limits.cache_cap.max(1)
            && let Some((oldest, _)) = self
                .callers
                .iter()
                .min_by_key(|(_, c)| c.used)
                .map(|(k, c)| (k.clone(), c.used))
        {
            self.callers.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let caller = self
            .callers
            .entry(name.to_owned())
            .or_insert_with(|| Caller {
                all: TokenBucket::new(limits.all, now),
                mutate: TokenBucket::new(limits.mutate, now),
                schema: TokenBucket::new(limits.schema, now),
                viewer: TokenBucket::new(limits.viewer, now),
                used: tick,
            });
        caller.used = tick;
        if !caller.all.allow(now) {
            return false;
        }
        match class {
            RateClass::Read => true,
            RateClass::Mutate => caller.mutate.allow(now),
            RateClass::Schema => caller.schema.allow(now),
            RateClass::Viewer => caller.viewer.allow(now),
        }
    }

    /// Global credential-lookup bucket (checked before a bus-daemon round trip).
    pub fn check_lookup(&mut self, now: Instant) -> bool {
        self.lookup.allow(now)
    }

    #[cfg(test)]
    pub fn caller_count(&self) -> usize {
        self.callers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_exhausts_then_refills() {
        let mut b = TokenBucket::new(BucketSpec::new(10.0, 2.0), Instant::now());
        let t0 = b.last;
        assert!(b.allow(t0));
        assert!(b.allow(t0));
        assert!(!b.allow(t0));
        // 100 ms at 10/s gives one token.
        assert!(b.allow(t0 + Duration::from_millis(100)));
        assert!(!b.allow(t0 + Duration::from_millis(100)));
        // A long pause never exceeds the burst.
        let t1 = t0 + Duration::from_secs(60);
        assert!(b.allow(t1));
        assert!(b.allow(t1));
        assert!(!b.allow(t1));
    }

    #[test]
    fn classes_have_separate_buckets_and_the_all_bucket_always_counts() {
        let limits = Limits {
            all: BucketSpec::new(0.0, 1.0),
            mutate: BucketSpec::new(0.0, 10.0),
            ..Limits::default()
        };
        let mut r = RateLimiter::new(limits);
        let t = Instant::now();
        assert!(r.check(":1.1", RateClass::Mutate, t));
        assert!(!r.check(":1.1", RateClass::Read, t), "all bucket is empty");
        assert!(r.check(":1.2", RateClass::Read, t), "buckets are per name");
    }

    #[test]
    fn caller_map_is_bounded() {
        let limits = Limits {
            cache_cap: 4,
            all: BucketSpec::new(0.0, 100.0),
            ..Limits::default()
        };
        let mut r = RateLimiter::new(limits);
        let t = Instant::now();
        for i in 0..20 {
            assert!(r.check(&format!(":1.{i}"), RateClass::Read, t));
        }
        assert!(r.caller_count() <= 4);
    }

    #[test]
    fn the_lookup_bucket_is_global() {
        let limits = Limits {
            lookup: BucketSpec::new(0.0, 2.0),
            ..Limits::default()
        };
        let mut r = RateLimiter::new(limits);
        let t = Instant::now();
        assert!(r.check_lookup(t));
        assert!(r.check_lookup(t));
        assert!(!r.check_lookup(t));
    }
}
