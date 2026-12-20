// SPDX-License-Identifier: GPL-3.0-or-later
//! Redacted counters and health snapshots for the fact runtime (ADR-0024 sections 2.6, 2.11;
//! PR-3: no fact content, at most counters and source identity metadata in diagnostics).

use std::fmt::Write as _;
use std::sync::Arc;

use gorca_model::fact::SourceId;
use gorca_model::sem::{SourceClass, TrustTier};

use crate::admit::{RejectReason, Scope};
use crate::port::PortStats;
use crate::state::SourceState;

/// Runtime-side counters of one source (port counters are aggregated separately).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceMetrics {
    /// Facts admitted and emitted to the writer.
    pub admitted: u64,
    /// Rejected facts by admission reason.
    pub rejected: Vec<(RejectReason, u64)>,
    /// Page-derived strings truncated to 1 KiB.
    pub truncated: u64,
    /// Facts parked because their anchor was unbound.
    pub parked: u64,
    /// Parked facts dropped (expired or rejected on retry).
    pub parked_dropped: u64,
    /// Admitted registers whose TTL expired.
    pub expired: u64,
    /// Pending facts discarded because their scope was masked or closed.
    pub dropped_on_mask: u64,
    /// Admission-time sequence collisions (the port counts offer-time collisions).
    pub admission_seq_collisions: u64,
    /// Older or duplicate sequences ignored at admission.
    pub superseded: u64,
    /// Duplicate sequences ignored at admission.
    pub duplicates: u64,
    /// Retractions for a register that does not exist (already Unknown; no-op).
    pub retract_noops: u64,
    /// State transitions of any attached scope.
    pub transitions: u64,
    pub masks: u64,
    pub unmasks: u64,
    pub revokes: u64,
    pub purges: u64,
    pub throttles: u64,
    pub quiets: u64,
    pub quarantines: u64,
    pub pauses: u64,
    pub violations: u64,
    pub notices: u64,
    pub released_scopes: u64,
}

impl SourceMetrics {
    pub(crate) fn rejected(&mut self, reason: RejectReason) {
        if let Some(entry) = self.rejected.iter_mut().find(|(r, _)| *r == reason) {
            entry.1 = entry.1.saturating_add(1);
        } else {
            self.rejected.push((reason, 1));
        }
    }

    #[must_use]
    pub fn rejected_total(&self) -> u64 {
        self.rejected.iter().map(|(_, n)| *n).sum()
    }
}

/// Health and counters of one source; contains no fact values and no subject keys.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceHealth {
    pub source: SourceId,
    pub name: Arc<str>,
    pub class: SourceClass,
    pub tier: TrustTier,
    /// Attached scopes with their current state (sorted by scope).
    pub scopes: Vec<(Scope, SourceState)>,
    /// Admitted registers currently held by the runtime for this source.
    pub registers: u32,
    /// Facts currently parked for this source.
    pub parked: u16,
    /// Offer-path counters aggregated over the source's ports.
    pub ports: PortStats,
    pub metrics: SourceMetrics,
}

impl SourceHealth {
    /// One redacted line for diagnostics bundles and logs (no content, no subject keys).
    #[must_use]
    pub fn render(&self) -> String {
        let states: Vec<String> = self
            .scopes
            .iter()
            .map(|(s, st)| {
                let doc = s.doc.map_or_else(|| "-".to_owned(), |d| d.to_string());
                format!("doc={doc}:{st:?}")
            })
            .collect();
        let mut line = String::new();
        let _ = write!(
            line,
            "fact-source slot={} gen={} name={} class={} tier={} states=[{}] registers={} parked={} offers={} accepted={} coalesced={} throttled={} collisions={} admitted={} rejected={} expired={}",
            self.source.slot,
            self.source.generation,
            self.name,
            self.class.name(),
            self.tier.name(),
            states.join(","),
            self.registers,
            self.parked,
            self.ports.offers,
            self.ports.accepted,
            self.ports.coalesced,
            self.ports.throttled,
            self.ports.seq_collisions + self.metrics.admission_seq_collisions,
            self.metrics.admitted,
            self.metrics.rejected_total(),
            self.metrics.expired,
        );
        line
    }
}

/// A whole-runtime diagnostics snapshot (redacted; bounded by the tracked sources and queues).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Diagnostics {
    pub sources: Vec<SourceHealth>,
    pub pending_purges: usize,
    pub timer_entries: usize,
    pub queued_facts: usize,
    pub dead_port_entries: usize,
}

impl Diagnostics {
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        for s in &self.sources {
            out.push_str(&s.render());
            out.push('\n');
        }
        let _ = writeln!(
            out,
            "fact-runtime sources={} pending_purge_entries={} timers={} queued={} dead_port_entries={}",
            self.sources.len(),
            self.pending_purges,
            self.timer_entries,
            self.queued_facts,
            self.dead_port_entries,
        );
        out
    }
}
