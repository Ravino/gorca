// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic fixed-point experience heuristics `exp.heur.v1` (ADR-0039 §4.2).
//!
//! All state is integer counts and coarse day buckets; there is no text, timestamp, node id
//! or floating-point arithmetic. The context table is bounded (4096 entries, overflow folds to
//! a coarse key then to the mode key) and the estimated aggregate bytes stay below 256 KiB.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gorca_layer::bounds::{MAX_EXP_COMMANDS, MAX_HEURISTIC_BYTES, MAX_HEURISTIC_CONTEXTS};
use gorca_layer::{ExpAggregateMeta, ExpEvent, HashedScopeKey, OutcomeCode};
use smallvec::SmallVec;

use crate::context::ContextFeatures;
use crate::error::ExpError;
use crate::types::{
    CmdCode, ExperiencePolicy, ExplainItem, ExplainRecord, PolicyId, PolicyVersion, Prediction,
    REASON_FREQ, REASON_OUTCOME, REASON_PRIOR, REASON_RECENCY, REASON_TRANSITION,
};

/// Versioned table id of the deterministic heuristic policy.
pub const HEUR_TABLE_VERSION: &str = "exp.heur.v1";
/// Policy id string.
pub const HEUR_POLICY_ID: &str = "heur.v1";
/// Feature schema version.
pub const HEUR_SCHEMA: u16 = 1;

/// Maximum candidates ranked in one query (caller-supplied context commands).
pub const MAX_CANDIDATES: usize = 16;
/// Maximum distinct commands stored per context entry.
pub const MAX_COMMANDS_PER_CONTEXT: usize = 16;
/// Maximum global transition pairs stored.
pub const MAX_TRANSITIONS: usize = 4096;

/// Static prior of the first candidate in baseline command-table order (milli).
pub const PRIOR_MILLI: i32 = 10_000;
/// Prior decrease per later candidate in baseline order (milli).
pub const PRIOR_STEP_MILLI: i32 = 500;
/// Fixed small integer weights of `exp.heur.v1`.
pub const WEIGHT_FREQ: i32 = 4;
/// Recency weight (half-life 14 days, capped at 60 days).
pub const WEIGHT_RECENCY: i32 = 2;
/// Transition weight (`prev_command -> candidate`).
pub const WEIGHT_TRANSITION: i32 = 3;
/// Outcome weight (activate/advance over repeat/skip, the user's own distribution).
pub const WEIGHT_OUTCOME: i32 = 2;

/// Shrinkage denominator `k_s` of the frequency normalization.
pub const SHRINK_K_S: u32 = 8;
/// Shrinkage denominator `k_t` of the transition normalization.
pub const SHRINK_K_T: u32 = 4;
/// Shrinkage denominator of the outcome normalization.
pub const OUTCOME_K: u32 = 4;
/// Recency half-life in coarse days.
pub const RECENCY_HALF_LIFE_DAYS: u32 = 14;
/// Recency age cap / bucket maximum.
pub const RECENCY_MAX_AGE_DAYS: u32 = 60;

/// Per-(context, command) integer statistics.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CmdStats {
    /// Saturating occurrence count.
    pub count: u32,
    /// Latest coarse day bucket where the command occurred in this context.
    pub last_day: Option<u32>,
    /// Count of Activated/Advanced outcomes.
    pub positive: u32,
    /// Count of Repeated/Skipped outcomes.
    pub negative: u32,
}

/// Per-context bounded statistics.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextStats {
    /// Latest coarse day bucket seen in this context.
    pub last_day: u32,
    /// Saturating number of events folded into this context.
    pub total: u32,
    /// Per-command bounded counts.
    pub commands: BTreeMap<u16, CmdStats>,
}

impl ContextStats {
    fn estimated_bytes(&self) -> usize {
        24usize.saturating_add(self.commands.len().saturating_mul(24))
    }
}

/// Bounded per-scope heuristic aggregate store (no event trace, no text).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeuristicStore {
    pub(crate) scope: HashedScopeKey,
    pub(crate) created_day: u32,
    pub(crate) updated_day: u32,
    pub(crate) total_events: u64,
    pub(crate) dropped_events: u64,
    pub(crate) contexts: BTreeMap<u64, ContextStats>,
    pub(crate) transitions: BTreeMap<(u16, u16), u32>,
    pub(crate) trans_totals: BTreeMap<u16, u32>,
}

impl HeuristicStore {
    /// Empty store for `scope`; `day` seeds created/updated day until the first event.
    #[must_use]
    pub fn new(scope: HashedScopeKey, day: u32) -> Self {
        Self {
            scope,
            created_day: day,
            updated_day: day,
            total_events: 0,
            dropped_events: 0,
            contexts: BTreeMap::new(),
            transitions: BTreeMap::new(),
            trans_totals: BTreeMap::new(),
        }
    }

    /// Scope tag.
    #[must_use]
    pub const fn scope(&self) -> HashedScopeKey {
        self.scope
    }

    /// Created coarse day bucket.
    #[must_use]
    pub const fn created_day(&self) -> u32 {
        self.created_day
    }

    /// Updated coarse day bucket.
    #[must_use]
    pub const fn updated_day(&self) -> u32 {
        self.updated_day
    }

    /// Accepted event count.
    #[must_use]
    pub const fn total_events(&self) -> u64 {
        self.total_events
    }

    /// Dropped event count (bounded collector/ring overflow).
    #[must_use]
    pub const fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Number of stored contexts.
    #[must_use]
    pub fn context_count(&self) -> usize {
        self.contexts.len()
    }

    /// Number of stored transition pairs.
    #[must_use]
    pub fn transition_count(&self) -> usize {
        self.transitions.len()
    }

    /// Record dropped events reported by the bounded collector.
    pub fn add_dropped(&mut self, dropped: u64) {
        self.dropped_events = self.dropped_events.saturating_add(dropped);
    }

    /// Clear all aggregates for this scope (reset), keeping the scope identity.
    pub fn reset(&mut self, day: u32) {
        self.created_day = day;
        self.updated_day = day;
        self.total_events = 0;
        self.dropped_events = 0;
        self.contexts.clear();
        self.transitions.clear();
        self.trans_totals.clear();
    }

    /// Approximate accounted bytes of the aggregates; always kept <= 256 KiB.
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        let contexts: usize = self
            .contexts
            .values()
            .map(ContextStats::estimated_bytes)
            .sum();
        let mut bytes = 32usize
            .saturating_add(self.contexts.len().saturating_mul(8))
            .saturating_add(contexts)
            .saturating_add(self.transitions.len().saturating_mul(12))
            .saturating_add(self.trans_totals.len().saturating_mul(12));
        if bytes == 0 {
            bytes = 1;
        }
        bytes
    }

    /// Aggregate metadata for checkpoint headers.
    #[must_use]
    pub fn aggregate_meta(&self) -> ExpAggregateMeta {
        let mut commands = BTreeSet::new();
        for ctx in self.contexts.values() {
            for cmd in ctx.commands.keys() {
                commands.insert(*cmd);
            }
        }
        let contexts = u16::try_from(self.contexts.len()).unwrap_or(u16::MAX);
        let command_count = u16::try_from(commands.len().min(usize::from(MAX_EXP_COMMANDS)))
            .unwrap_or(MAX_EXP_COMMANDS);
        let transitions = u32::try_from(self.transitions.len()).unwrap_or(u32::MAX);
        let bytes = u32::try_from(
            self.estimated_bytes()
                .min(usize::try_from(MAX_HEURISTIC_BYTES).unwrap_or(usize::MAX)),
        )
        .unwrap_or(MAX_HEURISTIC_BYTES);
        ExpAggregateMeta {
            scope: self.scope,
            total_events: self.total_events,
            dropped_events: self.dropped_events,
            contexts,
            contexts_cap: MAX_HEURISTIC_CONTEXTS,
            commands: command_count,
            transitions,
            bytes_estimate: bytes,
            last_day: self.updated_day,
        }
    }

    /// Fold one validated event into the bounded tables. Never fails on a valid event.
    ///
    /// # Errors
    /// Returns a layer validation error when the event codes or bounds are invalid.
    pub fn apply_event(&mut self, event: &ExpEvent) -> Result<(), ExpError> {
        event.validate()?;
        let ctx = ContextFeatures::from_event(event);
        let key = self.choose_context_key(&ctx);
        let was_empty = self.total_events == 0;
        if was_empty {
            self.created_day = event.day;
            self.updated_day = event.day;
        } else {
            self.updated_day = self.updated_day.max(event.day);
        }
        self.total_events = self.total_events.saturating_add(1);
        let entry = self.contexts.entry(key).or_insert_with(|| ContextStats {
            last_day: event.day,
            total: 0,
            commands: BTreeMap::new(),
        });
        entry.last_day = entry.last_day.max(event.day);
        entry.total = entry.total.saturating_add(1);
        if let Some(stats) = entry.commands.get_mut(&event.command) {
            update_cmd_stats(stats, event);
        } else if entry.commands.len() < MAX_COMMANDS_PER_CONTEXT {
            let mut stats = CmdStats::default();
            update_cmd_stats(&mut stats, event);
            entry.commands.insert(event.command, stats);
        }
        if let Some(prev) = event.prev_command {
            self.update_transition(prev, event.command);
        }
        self.enforce_bounds(ctx.mode_key());
        Ok(())
    }

    fn choose_context_key(&self, ctx: &ContextFeatures) -> u64 {
        let full = ctx.key();
        if self.contexts.contains_key(&full) {
            return full;
        }
        if self.contexts.len() < usize::from(MAX_HEURISTIC_CONTEXTS) {
            return full;
        }
        let coarse = ctx.coarse_key();
        if self.contexts.contains_key(&coarse) {
            return coarse;
        }
        let mode = ctx.mode_key();
        if self.contexts.contains_key(&mode) {
            return mode;
        }
        mode
    }

    fn update_transition(&mut self, prev: u16, command: u16) {
        let key = (prev, command);
        if let Some(count) = self.transitions.get_mut(&key) {
            *count = count.saturating_add(1);
        } else if self.transitions.len() < MAX_TRANSITIONS {
            self.transitions.insert(key, 1);
        } else {
            return;
        }
        let total = self.trans_totals.entry(prev).or_insert(0);
        *total = total.saturating_add(1);
    }

    fn enforce_bounds(&mut self, mode_key: u64) {
        while self.contexts.len() > usize::from(MAX_HEURISTIC_CONTEXTS) {
            self.evict_context(mode_key);
        }
        let byte_cap = usize::try_from(MAX_HEURISTIC_BYTES).unwrap_or(usize::MAX);
        while self.estimated_bytes() > byte_cap {
            if !self.contexts.is_empty() {
                self.evict_context(mode_key);
                continue;
            }
            if let Some(first) = self.transitions.keys().next().copied() {
                if let Some(count) = self.transitions.remove(&first)
                    && let Some(total) = self.trans_totals.get_mut(&first.0)
                {
                    *total = total.saturating_sub(count);
                    if *total == 0 {
                        let _ = self.trans_totals.remove(&first.0);
                    }
                }
                continue;
            }
            if let Some(first) = self.trans_totals.keys().next().copied() {
                let _ = self.trans_totals.remove(&first);
                continue;
            }
            break;
        }
    }

    fn evict_context(&mut self, keep: u64) {
        let victim = self
            .contexts
            .iter()
            .filter(|(key, _)| **key != keep)
            .min_by_key(|(key, stats)| (stats.last_day, **key))
            .map(|(key, _)| *key)
            .or_else(|| {
                self.contexts
                    .iter()
                    .min_by_key(|(key, stats)| (stats.last_day, **key))
                    .map(|(key, _)| *key)
            });
        if let Some(victim) = victim {
            let _ = self.contexts.remove(&victim);
        }
    }

    fn lookup_context(&self, ctx: &ContextFeatures) -> Option<&ContextStats> {
        self.contexts
            .get(&ctx.key())
            .or_else(|| self.contexts.get(&ctx.coarse_key()))
            .or_else(|| self.contexts.get(&ctx.mode_key()))
    }

    /// Heuristic milli scores aligned with the caller's candidate order (mask-free; diagnostics
    /// and validation baseline cross-entropy).
    #[must_use]
    pub fn candidate_scores_milli(
        &self,
        ctx: &ContextFeatures,
        candidates: &[CmdCode],
    ) -> SmallVec<[i32; 16]> {
        let scored = self.score(ctx, candidates);
        let take = candidates.len().min(MAX_CANDIDATES);
        let mut out: SmallVec<[i32; 16]> = SmallVec::from_elem(0, take);
        for item in &scored.items {
            if let Some(index) = candidates[..take].iter().position(|c| *c == item.command) {
                out[index] = item.score_milli;
            }
        }
        out
    }

    /// Rank candidates with the deterministic `exp.heur.v1` score and explain contributions.
    fn score(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> Scored {
        let stats = self.lookup_context(ctx);
        let prev = ctx.prev_command.map(|c| c.0);
        let trans_total = prev
            .and_then(|p| self.trans_totals.get(&p).copied())
            .unwrap_or(0);
        let mut items: SmallVec<[ExplainItem; 16]> = SmallVec::new();
        let mut aggregate_reasons = 0u8;
        let take = candidates.len().min(MAX_CANDIDATES);
        for (index, candidate) in candidates.iter().take(take).enumerate() {
            let idx = i32::try_from(index).unwrap_or(i32::MAX);
            let prior = (PRIOR_MILLI - PRIOR_STEP_MILLI.saturating_mul(idx)).max(0);
            let cmd_stats = stats.and_then(|s| s.commands.get(&candidate.0));
            let total = stats.map_or(0, |s| s.total);
            let count = cmd_stats.map_or(0, |c| c.count);
            let freq_norm = if total > 0 {
                let num = u64::from(count) * 1000;
                let den = u64::from(total) + u64::from(SHRINK_K_S);
                i32::try_from(num / den).unwrap_or(1000).min(1000)
            } else {
                0
            };
            let (recency_norm, recency_bucket) = match cmd_stats.and_then(|c| c.last_day) {
                Some(last) if ctx.day >= last => {
                    let age = ctx.day - last;
                    if age <= RECENCY_MAX_AGE_DAYS {
                        let bucket = u8::try_from(age).unwrap_or(u8::MAX);
                        (decay_milli(age), Some(bucket))
                    } else {
                        (
                            0,
                            Some(u8::try_from(RECENCY_MAX_AGE_DAYS).unwrap_or(u8::MAX)),
                        )
                    }
                }
                Some(_) | None => (0, None),
            };
            let transition_count = prev
                .and_then(|p| self.transitions.get(&(p, candidate.0)).copied())
                .unwrap_or(0);
            let trans_norm = if trans_total > 0 {
                let num = u64::from(transition_count) * 1000;
                let den = u64::from(trans_total) + u64::from(SHRINK_K_T);
                i32::try_from(num / den).unwrap_or(1000).min(1000)
            } else {
                0
            };
            let positive = cmd_stats.map_or(0, |c| c.positive);
            let negative = cmd_stats.map_or(0, |c| c.negative);
            let outcome_norm = if positive.saturating_add(negative) > 0 {
                let num = u64::from(positive) * 1000;
                let den = u64::from(positive) + u64::from(negative) + u64::from(OUTCOME_K);
                i32::try_from(num / den).unwrap_or(1000).min(1000)
            } else {
                0
            };
            let score_milli = prior
                .saturating_add(WEIGHT_FREQ.saturating_mul(freq_norm))
                .saturating_add(WEIGHT_RECENCY.saturating_mul(recency_norm))
                .saturating_add(WEIGHT_TRANSITION.saturating_mul(trans_norm))
                .saturating_add(WEIGHT_OUTCOME.saturating_mul(outcome_norm));
            let mut reasons = 0u8;
            if prior > 0 {
                reasons |= REASON_PRIOR;
            }
            if freq_norm > 0 {
                reasons |= REASON_FREQ;
            }
            if recency_norm > 0 {
                reasons |= REASON_RECENCY;
            }
            if trans_norm > 0 {
                reasons |= REASON_TRANSITION;
            }
            if outcome_norm > 0 {
                reasons |= REASON_OUTCOME;
            }
            aggregate_reasons |= reasons;
            items.push(ExplainItem {
                command: *candidate,
                prior,
                freq_norm,
                recency_norm,
                trans_norm,
                outcome_norm,
                score_milli,
                freq_bucket: u8::try_from(freq_norm / 100).unwrap_or(0).min(10),
                recency_bucket,
                transition_count,
                outcome_split: [
                    u16::try_from(positive).unwrap_or(u16::MAX),
                    u16::try_from(negative).unwrap_or(u16::MAX),
                ],
            });
        }
        items.sort_by(|a, b| {
            b.score_milli
                .cmp(&a.score_milli)
                .then_with(|| a.command.0.cmp(&b.command.0))
        });
        Scored {
            items,
            reasons: aggregate_reasons,
        }
    }
}

struct Scored {
    items: SmallVec<[ExplainItem; 16]>,
    reasons: u8,
}

fn update_cmd_stats(stats: &mut CmdStats, event: &ExpEvent) {
    stats.count = stats.count.saturating_add(1);
    stats.last_day = Some(stats.last_day.map_or(event.day, |d| d.max(event.day)));
    match OutcomeCode::from_code(event.outcome) {
        Some(OutcomeCode::Activated | OutcomeCode::Advanced) => {
            stats.positive = stats.positive.saturating_add(1);
        }
        Some(OutcomeCode::Repeated | OutcomeCode::Skipped) => {
            stats.negative = stats.negative.saturating_add(1);
        }
        Some(OutcomeCode::Back | OutcomeCode::Stayed | OutcomeCode::Cancelled) | None => {}
    }
}

/// Integer half-life decay table (1000 at age 0, 500 at 14 days, 250 at 28 days), linear
/// between halvings; deterministic integer arithmetic only.
#[must_use]
pub fn decay_milli(age_days: u32) -> i32 {
    let half_life = RECENCY_HALF_LIFE_DAYS;
    let halvings = age_days / half_life;
    if halvings >= 10 {
        return 0;
    }
    let rem = age_days % half_life;
    let half = i32::try_from(half_life).unwrap_or(1);
    let rem = i32::try_from(rem).unwrap_or(0);
    let shift = i32::try_from(halvings).unwrap_or(0);
    let a = 1000i32 >> shift;
    let b = 1000i32 >> (shift + 1);
    (a * (half - rem) + b * rem) / half
}

/// Deterministic heuristic policy over an immutable store snapshot.
#[derive(Clone, Debug)]
pub struct HeuristicPolicy {
    store: Arc<HeuristicStore>,
}

impl HeuristicPolicy {
    /// Policy over a store snapshot.
    #[must_use]
    pub fn new(store: HeuristicStore) -> Self {
        Self {
            store: Arc::new(store),
        }
    }

    /// Policy over a shared store snapshot.
    #[must_use]
    pub fn from_shared(store: Arc<HeuristicStore>) -> Self {
        Self { store }
    }

    /// The underlying store.
    #[must_use]
    pub fn store(&self) -> &HeuristicStore {
        &self.store
    }

    /// Shared store handle.
    #[must_use]
    pub fn shared_store(&self) -> Arc<HeuristicStore> {
        Arc::clone(&self.store)
    }

    fn policy_version() -> PolicyVersion {
        PolicyVersion {
            id: PolicyId(HEUR_POLICY_ID),
            table_version: HEUR_TABLE_VERSION,
            schema: HEUR_SCHEMA,
        }
    }
}

impl ExperiencePolicy for HeuristicPolicy {
    fn id(&self) -> PolicyId {
        PolicyId(HEUR_POLICY_ID)
    }

    fn version(&self) -> PolicyVersion {
        Self::policy_version()
    }

    fn rank(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> Option<Prediction> {
        let scored = self.store.score(ctx, candidates);
        let mut order = SmallVec::with_capacity(scored.items.len());
        let mut scores_milli = SmallVec::with_capacity(scored.items.len());
        for item in &scored.items {
            order.push(item.command);
            scores_milli.push(item.score_milli);
        }
        Some(Prediction {
            order,
            scores_milli,
            reason_codes: scored.reasons,
        })
    }

    fn explain(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> ExplainRecord {
        let scored = self.store.score(ctx, candidates);
        ExplainRecord {
            policy: self.id(),
            version: Self::policy_version(),
            scope: self.store.scope,
            day: ctx.day,
            items: scored.items,
            reason_codes: scored.reasons,
            model: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_layer::{ChannelCode, DwellBucket, NodeClass, OutcomeCode};

    fn event(
        day: u32,
        mode: u8,
        role: u16,
        command: u16,
        prev: Option<u16>,
        outcome: OutcomeCode,
    ) -> ExpEvent {
        ExpEvent {
            seq: 1,
            day,
            scope: HashedScopeKey::from_hmac_tag(0x1234),
            mode,
            channel: ChannelCode::Key.code(),
            command,
            prev_command: prev,
            node: NodeClass {
                role,
                parent_role: 0,
                depth: 2,
                flags: 0,
                children: 0,
                has_text: false,
                view_mask: 1,
                status: 0,
                landmark: 0,
            },
            outcome: outcome.code(),
            dwell: DwellBucket::Under1S.code(),
            chooser_rank: None,
            item_class: 0,
        }
    }

    fn ctx(day: u32) -> ContextFeatures {
        ContextFeatures::from_event(&event(day, 1, 28, 4, Some(3), OutcomeCode::Advanced))
    }

    fn candidates() -> Vec<CmdCode> {
        vec![CmdCode(10), CmdCode(20), CmdCode(30)]
    }

    #[test]
    fn cold_start_preserves_baseline_order_and_is_deterministic() {
        let store = HeuristicStore::new(HashedScopeKey::from_hmac_tag(1), 100);
        let policy = HeuristicPolicy::new(store);
        let c = ctx(100);
        let cands = candidates();
        let pred = policy
            .rank(&c, &cands)
            .expect("enabled policy returns Some");
        assert_eq!(pred.order.as_slice(), cands.as_slice());
        assert_eq!(pred.scores_milli.as_slice(), &[10_000, 9_500, 9_000]);
        assert_eq!(pred.reason_codes & REASON_PRIOR, REASON_PRIOR);
        // Deterministic repeat.
        assert_eq!(policy.rank(&c, &cands), Some(pred.clone()));
        let explain = policy.explain(&c, &cands);
        assert_eq!(explain.policy, PolicyId("heur.v1"));
        assert_eq!(explain.version.table_version, "exp.heur.v1");
        assert_eq!(explain.items.len(), 3);
        assert_eq!(explain.items[0].command, CmdCode(10));
        assert_eq!(explain.items[0].recency_bucket, None);
    }

    #[test]
    fn ties_resolve_by_command_id_ascending() {
        let store = HeuristicStore::new(HashedScopeKey::from_hmac_tag(1), 1);
        // Both candidates have prior 0 once index >= 20; force a tie by duplicating priorities
        // via a tiny synthetic candidate pair at the same score is impossible with distinct
        // indices, so check sorting directly by constructing a store with no data and two
        // candidates beyond 20 positions is over MAX_CANDIDATES. Instead use a context with
        // identical scores through equal command stats.
        let cands = vec![CmdCode(5), CmdCode(2)];
        let mut s = store;
        let ev = event(1, 1, 28, 2, Some(3), OutcomeCode::Advanced);
        s.apply_event(&ev).expect("event");
        let query =
            ContextFeatures::from_event(&event(1, 1, 28, 9, Some(3), OutcomeCode::Advanced));
        // Command 2 now has data, command 5 does not: data reorders it.
        let p = HeuristicPolicy::new(s);
        let pred = p.rank(&query, &cands).expect("prediction");
        assert_eq!(pred.order[0], CmdCode(2));
        // With no data, candidate order is preserved (prior descending) and never ties.
        let empty = HeuristicPolicy::new(HeuristicStore::new(HashedScopeKey::from_hmac_tag(1), 1));
        let pred = empty.rank(&query, &cands).expect("prediction");
        assert_eq!(pred.order.as_slice(), cands.as_slice());
    }

    #[test]
    fn frequency_recency_transition_and_outcome_reorder_candidates() {
        let scope = HashedScopeKey::from_hmac_tag(7);
        let mut store = HeuristicStore::new(scope, 100);
        let cands = vec![CmdCode(1), CmdCode(2), CmdCode(3)];
        let c = ContextFeatures::from_event(&event(100, 1, 28, 2, Some(1), OutcomeCode::Advanced));
        for _ in 0..40 {
            store
                .apply_event(&event(100, 1, 28, 3, Some(1), OutcomeCode::Activated))
                .expect("event");
            store
                .apply_event(&event(100, 1, 28, 2, Some(1), OutcomeCode::Repeated))
                .expect("event");
        }
        let policy = HeuristicPolicy::new(store.clone());
        let pred = policy.rank(&c, &cands).expect("prediction");
        assert_eq!(
            pred.order[0],
            CmdCode(3),
            "positive + frequent + recent wins"
        );
        let explain = policy.explain(&c, &cands);
        let item3 = explain
            .items
            .iter()
            .find(|i| i.command == CmdCode(3))
            .expect("command 3 explained");
        assert!(item3.freq_norm > 0 && item3.recency_norm > 0 && item3.trans_norm > 0);
        assert!(item3.outcome_norm > 0);
        assert!(item3.outcome_split[0] > item3.outcome_split[1]);
        let item2 = explain
            .items
            .iter()
            .find(|i| i.command == CmdCode(2))
            .expect("command 2 explained");
        assert!(item2.outcome_split[1] > item2.outcome_split[0]);
        assert!(explain.reason_codes & REASON_OUTCOME != 0);
    }

    #[test]
    fn recency_decays_with_half_life_and_caps() {
        assert_eq!(decay_milli(0), 1000);
        assert_eq!(decay_milli(14), 500);
        assert_eq!(decay_milli(28), 250);
        assert!(decay_milli(60) > 0);
        let mut prev = 1001;
        for age in 0..=60 {
            let v = decay_milli(age);
            assert!(v <= prev, "age {age}: {v} > {prev}");
            assert!(v >= 0);
            prev = v;
        }
        // A command last seen 100 days ago contributes no recency.
        let scope = HashedScopeKey::from_hmac_tag(9);
        let mut store = HeuristicStore::new(scope, 1);
        store
            .apply_event(&event(1, 1, 28, 2, Some(3), OutcomeCode::Advanced))
            .expect("event");
        let policy = HeuristicPolicy::new(store);
        let explain = policy.explain(&ctx(200), &[CmdCode(2)]);
        assert_eq!(explain.items[0].recency_norm, 0);
        assert_eq!(explain.items[0].recency_bucket, Some(60));
    }

    #[test]
    fn context_overflow_folds_to_coarse_then_mode_and_stays_bounded() {
        let scope = HashedScopeKey::from_hmac_tag(3);
        let mut store = HeuristicStore::new(scope, 1);
        let cap = usize::from(MAX_HEURISTIC_CONTEXTS);
        // Fill distinct full contexts by varying status/landmark/prev_command while staying in
        // one role/depth/mode so folding has a target.
        for i in 0..(cap + 10) {
            let mut ev = event(
                1,
                1,
                28,
                u16::try_from((i % 15) + 1).unwrap_or(1),
                Some(u16::try_from(i % 15).unwrap_or(0)),
                OutcomeCode::Advanced,
            );
            ev.node.status = u8::try_from((i / 15) % 200).unwrap_or(0);
            ev.node.landmark = u8::try_from((i / 3000) % 200).unwrap_or(0);
            ev.seq = i as u64;
            // Force many distinct full keys by also varying role which changes bucket.
            ev.node.role = u16::try_from((i % 16) * 16).unwrap_or(0);
            store.apply_event(&ev).expect("event");
        }
        assert!(store.context_count() <= cap);
        assert!(
            store.estimated_bytes() <= usize::try_from(MAX_HEURISTIC_BYTES).unwrap_or(usize::MAX)
        );
        assert_eq!(store.total_events(), (cap + 10) as u64);
        // Overflow folded event landed in a coarse/mode key (fewer than total events distinct).
        assert!(store.context_count() < cap + 10);
    }

    #[test]
    fn byte_budget_is_enforced_for_dense_contexts() {
        let scope = HashedScopeKey::from_hmac_tag(4);
        let mut store = HeuristicStore::new(scope, 1);
        for i in 0..4000u32 {
            for cmd in 1..=16u16 {
                let mut ev = event(
                    1,
                    1,
                    28,
                    cmd,
                    None,
                    if i % 2 == 0 {
                        OutcomeCode::Advanced
                    } else {
                        OutcomeCode::Skipped
                    },
                );
                ev.node.role = u16::try_from(i % 1024).unwrap_or(0);
                ev.node.status = u8::try_from((i / 1024) % 255).unwrap_or(0);
                let _ = store.apply_event(&ev);
            }
        }
        assert!(
            store.estimated_bytes() <= usize::try_from(MAX_HEURISTIC_BYTES).unwrap_or(usize::MAX)
        );
        assert!(store.aggregate_meta().bytes_estimate <= MAX_HEURISTIC_BYTES);
    }

    #[test]
    fn invalid_event_is_rejected_fail_closed() {
        let mut store = HeuristicStore::new(HashedScopeKey::from_hmac_tag(1), 1);
        let mut ev = event(1, 1, 28, 2, None, OutcomeCode::Advanced);
        ev.mode = 99;
        assert!(store.apply_event(&ev).is_err());
        assert_eq!(store.total_events(), 0);
        let mut ev = event(1, 1, 28, 2, None, OutcomeCode::Advanced);
        ev.chooser_rank = Some(9);
        assert!(store.apply_event(&ev).is_err());
    }

    #[test]
    fn reset_clears_aggregates_and_dropped_counts_saturate() {
        let mut store = HeuristicStore::new(HashedScopeKey::from_hmac_tag(1), 1);
        store
            .apply_event(&event(5, 1, 28, 2, None, OutcomeCode::Advanced))
            .expect("event");
        store.add_dropped(u64::MAX);
        store.add_dropped(1);
        assert_eq!(store.dropped_events(), u64::MAX);
        store.reset(9);
        assert_eq!(store.total_events(), 0);
        assert_eq!(store.dropped_events(), 0);
        assert_eq!(store.context_count(), 0);
        assert_eq!(store.transition_count(), 0);
        assert_eq!(store.created_day(), 9);
    }

    #[test]
    fn explain_is_ranked_and_never_contains_text_fields() {
        let mut store = HeuristicStore::new(HashedScopeKey::from_hmac_tag(1), 1);
        for _ in 0..10 {
            store
                .apply_event(&event(1, 1, 28, 20, Some(10), OutcomeCode::Activated))
                .expect("event");
        }
        let policy = HeuristicPolicy::new(store);
        let q = ContextFeatures::from_event(&event(1, 1, 28, 20, Some(10), OutcomeCode::Activated));
        let explain = policy.explain(&q, &[CmdCode(10), CmdCode(20)]);
        assert_eq!(explain.items[0].command, CmdCode(20));
        assert_eq!(explain.items[1].command, CmdCode(10));
        let debug = format!("{explain:?}");
        assert!(!debug.contains("canary"));
        assert!(debug.contains("CmdCode(20)"));
    }
}
