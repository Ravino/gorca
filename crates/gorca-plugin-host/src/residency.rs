// SPDX-License-Identifier: GPL-3.0-or-later
//! The startup residency share (ADR-0031 RS-1, ADR-0026 §2.4.8.7): which plugins may be
//! instantiated at startup within the 32 MiB / 50 ms budget.

/// Startup residency memory budget (32 MiB, ADR-0026 TBD-W8).
pub const STARTUP_BUDGET_BYTES: u64 = 32 << 20;
/// Startup residency CPU budget (50 ms).
pub const STARTUP_BUDGET_US: u64 = 50_000;

/// One loaded package considered for startup residency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Plugin id (the tie-breaker).
    pub id: String,
    /// T2 first-party package.
    pub first_party: bool,
    /// T3-trusted by the user (an untrusted or dev package is never resident).
    pub trusted: bool,
    /// No first-party application name; the manifest `class` only (no global names).
    /// Whether `class = "interactive"`.
    pub interactive: bool,
    /// Estimated resident memory (bytes).
    pub bytes: u64,
    /// Estimated startup CPU (microseconds).
    pub us: u64,
    /// Decayed activation count; 0 means never activated (never resident for a third party).
    pub activations: u64,
}

/// The result of [`plan_residents`]: resident ids in adoption priority order and the rest.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// Ids instantiated and warmed at startup, in order.
    pub resident: Vec<String>,
    /// Ids that stay on demand.
    pub on_demand: Vec<String>,
}

/// Select the resident set (RS-1): every first-party `interactive` package first, then trusted
/// third-party `interactive` packages that have been activated before, ordered by decayed
/// activation count descending and then by id, while the remaining startup budget (32 MiB and
/// 50 ms) allows. A never-activated third-party package and every untrusted, unlabelled or
/// refinement package are on demand.
#[must_use]
pub fn plan_residents(candidates: &[Candidate]) -> Plan {
    plan_within(candidates, STARTUP_BUDGET_BYTES, STARTUP_BUDGET_US)
}

/// [`plan_residents`] with explicit budgets (tests and diagnostics).
#[must_use]
pub fn plan_within(candidates: &[Candidate], budget_bytes: u64, budget_us: u64) -> Plan {
    let mut plan = Plan::default();
    let mut used_bytes = 0u64;
    let mut used_us = 0u64;
    let mut first: Vec<&Candidate> = Vec::new();
    let mut third: Vec<&Candidate> = Vec::new();
    for c in candidates {
        let eligible = c.interactive && (c.first_party || c.trusted);
        if eligible && c.first_party {
            first.push(c);
        } else if eligible && c.activations > 0 {
            third.push(c);
        } else {
            plan.on_demand.push(c.id.clone());
        }
    }
    first.sort_by(|a, b| a.id.cmp(&b.id));
    third.sort_by(|a, b| {
        b.activations
            .cmp(&a.activations)
            .then_with(|| a.id.cmp(&b.id))
    });
    for c in first {
        // First-party residency comes first; the budget is shared, so a first-party package that
        // alone overflowed it would still be resident (it is part of the base product).
        used_bytes = used_bytes.saturating_add(c.bytes);
        used_us = used_us.saturating_add(c.us);
        plan.resident.push(c.id.clone());
    }
    for c in third {
        let fits = used_bytes.saturating_add(c.bytes) <= budget_bytes
            && used_us.saturating_add(c.us) <= budget_us;
        if fits {
            used_bytes = used_bytes.saturating_add(c.bytes);
            used_us = used_us.saturating_add(c.us);
            plan.resident.push(c.id.clone());
        } else {
            plan.on_demand.push(c.id.clone());
        }
    }
    plan.on_demand.sort();
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(
        id: &str,
        first_party: bool,
        trusted: bool,
        interactive: bool,
        bytes: u64,
        us: u64,
        activations: u64,
    ) -> Candidate {
        Candidate {
            id: id.into(),
            first_party,
            trusted,
            interactive,
            bytes,
            us,
            activations,
        }
    }

    #[test]
    fn rs1_order_and_budget() {
        let candidates = vec![
            c("gorca.first", true, false, true, 2 << 20, 5_000, 0),
            c("example.never", false, true, true, 1 << 20, 1_000, 0),
            c("example.low", false, true, true, 10 << 20, 10_000, 3),
            c("example.high", false, true, true, 10 << 20, 10_000, 9),
            c("example.over", false, true, true, 25 << 20, 10_000, 4),
            c("example.untrusted", false, false, true, 1 << 20, 1_000, 99),
            c("example.refine", false, true, false, 1 << 20, 1_000, 99),
        ];
        let p = plan_residents(&candidates);
        assert_eq!(
            p.resident,
            vec!["gorca.first", "example.high", "example.low"],
            "first-party first, then decayed activation count descending"
        );
        // 2 + 10 + 10 = 22 MiB; example.over (25 MiB, 4 activations) does not fit.
        assert_eq!(
            p.on_demand,
            vec![
                "example.never",
                "example.over",
                "example.refine",
                "example.untrusted"
            ]
        );
        let small = plan_within(&candidates, 32 << 20, 16_000);
        assert_eq!(small.resident, vec!["gorca.first", "example.high"]);
        // Tie on activations falls back to id order.
        let tie = vec![
            c("example.b", false, true, true, 1, 1, 5),
            c("example.a", false, true, true, 1, 1, 5),
        ];
        assert_eq!(
            plan_residents(&tie).resident,
            vec!["example.a", "example.b"]
        );
    }
}
