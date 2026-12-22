// SPDX-License-Identifier: GPL-3.0-or-later
//! Exact integer coverage math (ADR-0036 §3.2–3.4): corrected fixed-denominator `phi`, edge
//! accessibility `psi`, endpoint coverage, statuses and classification.
//!
//! No floating point is used. All sums, products and comparisons are integer; products widen to
//! `u128`. Inputs are clamped to `0..=1000`, so every legal or hostile `u16` input stays within
//! the exact bounds of ADR-0036 P4.

use gorca_graph::NodeFeatures;

use crate::tables::{ReqClass, RequirementDecision, RequirementTable};
use crate::units::{
    Availability, CHANNEL_COUNT, ChannelMask, Context, Frac16, MILLI, Milli, ONE16, ReqVec,
    active_mask, round_half_up,
};

/// Coverage status of a node (ADR-0036 §3.4), evaluated in precedence order.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u8)]
pub enum CoverageStatus {
    Covered = 0,
    Partial = 1,
    Uncovered = 2,
    ExcludedStructural = 3,
    Redacted = 4,
    Unknown = 5,
}

/// Number of coverage statuses.
pub const STATUS_COUNT: usize = 6;

impl CoverageStatus {
    /// Every status in code order.
    pub const ALL: [CoverageStatus; STATUS_COUNT] = [
        CoverageStatus::Covered,
        CoverageStatus::Partial,
        CoverageStatus::Uncovered,
        CoverageStatus::ExcludedStructural,
        CoverageStatus::Redacted,
        CoverageStatus::Unknown,
    ];

    /// Stable code (`0..=5`).
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Decode a stable code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<CoverageStatus> {
        match code {
            0 => Some(CoverageStatus::Covered),
            1 => Some(CoverageStatus::Partial),
            2 => Some(CoverageStatus::Uncovered),
            3 => Some(CoverageStatus::ExcludedStructural),
            4 => Some(CoverageStatus::Redacted),
            5 => Some(CoverageStatus::Unknown),
            _ => None,
        }
    }

    /// Stable protocol name (JSONL export).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            CoverageStatus::Covered => "covered",
            CoverageStatus::Partial => "partial",
            CoverageStatus::Uncovered => "uncovered",
            CoverageStatus::ExcludedStructural => "excluded_structural",
            CoverageStatus::Redacted => "redacted",
            CoverageStatus::Unknown => "unknown",
        }
    }

    /// Whether the node was scored (`R > 0`: Covered, Partial or Uncovered).
    #[must_use]
    pub const fn is_scored(self) -> bool {
        matches!(
            self,
            CoverageStatus::Covered | CoverageStatus::Partial | CoverageStatus::Uncovered
        )
    }
}

/// Vertex coverage `phi(v, M)` with the corrected fixed denominator (ADR-0036 §3.2):
///
/// `phi = round_half_up( (sum_{m in M} r_m u_m k_m) * 65535 / (1000^2 * R) )`,
/// `R = sum_{m in C} r_m` over **all** channels, not over `M`.
///
/// A zero-requirement node (`R == 0`) has no `phi`; callers exclude it and this function
/// returns 0 (never dividing by zero). Inputs are clamped to per-mille `0..=1000`.
#[must_use]
pub fn phi(r: &ReqVec, u: &Availability, k: &Context, m: ChannelMask) -> Frac16 {
    let mut total: u128 = 0;
    let mut numerator: u128 = 0;
    for channel in crate::units::Channel::ALL {
        let i = channel.index();
        let ri = u128::from(r[i].clamped_value());
        total += ri;
        if m.contains(channel) {
            let ui = u128::from(u[i].clamped_value());
            let ki = u128::from(k[i].clamped_value());
            numerator += ri * ui * ki;
        }
    }
    if total == 0 {
        return Frac16::ZERO;
    }
    let denominator = u128::from(MILLI) * u128::from(MILLI) * total;
    let scaled = numerator * u128::from(ONE16);
    let q = round_half_up(scaled, denominator);
    Frac16(u16::try_from(q.min(u128::from(ONE16))).unwrap_or(ONE16))
}

/// Edge accessibility `psi(e) = round_half_up(min(c_i, c_j) * w / 1000)` (ADR-0036 §3.3).
/// `w` is clamped to `0..=1000`; `psi <= min(c_i, c_j)` and `psi = 0` iff `w = 0` or
/// `min(c_i, c_j) = 0`.
#[must_use]
pub fn psi(ci: Frac16, cj: Frac16, weight: Milli) -> Frac16 {
    let c = u128::from(ci.0.min(cj.0));
    let w = u128::from(weight.clamped_value());
    let q = round_half_up(c * w, u128::from(MILLI));
    Frac16(u16::try_from(q.min(u128::from(ONE16))).unwrap_or(ONE16))
}

/// Endpoint coverage `c(v)` used by `psi` and the alternative search (ADR-0036 §3.3):
/// scored content uses its `phi`; excluded structural containers are transparent (`1.0`);
/// redacted/unknown endpoints contribute `0`.
#[must_use]
pub fn endpoint_coverage(status: CoverageStatus, phi_q16: Frac16) -> Frac16 {
    match status {
        CoverageStatus::Covered | CoverageStatus::Partial | CoverageStatus::Uncovered => phi_q16,
        CoverageStatus::ExcludedStructural => Frac16::ONE,
        CoverageStatus::Redacted | CoverageStatus::Unknown => Frac16::ZERO,
    }
}

/// Classification of one node (requirements, class, status and coverage under `M_cur`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ClassifiedNode {
    pub status: CoverageStatus,
    pub class: ReqClass,
    pub req: ReqVec,
    pub phi: Frac16,
}

/// Classify a node from `NodeFeatures` under the current availability and context
/// (ADR-0036 §3.4 precedence: Redacted > Unknown > ExcludedStructural > Covered/Partial/
/// Uncovered). `Unknown != Absent`: a node whose states were never fetched is Unknown, not
/// proof of missing content; a fetched node with zero lengths is scored.
#[must_use]
pub fn classify(
    node: &NodeFeatures,
    availability: &Availability,
    context: &Context,
    theta: Frac16,
    table: &RequirementTable,
) -> ClassifiedNode {
    match table.evaluate(node) {
        RequirementDecision::Redacted => ClassifiedNode {
            status: CoverageStatus::Redacted,
            class: ReqClass::None,
            req: [Milli::ZERO; CHANNEL_COUNT],
            phi: Frac16::ZERO,
        },
        RequirementDecision::Unknown => ClassifiedNode {
            status: CoverageStatus::Unknown,
            class: ReqClass::None,
            req: [Milli::ZERO; CHANNEL_COUNT],
            phi: Frac16::ZERO,
        },
        RequirementDecision::Excluded => ClassifiedNode {
            status: CoverageStatus::ExcludedStructural,
            class: ReqClass::None,
            req: [Milli::ZERO; CHANNEL_COUNT],
            phi: Frac16::ZERO,
        },
        RequirementDecision::Scored { class, req } => {
            let r = [
                Milli::from_per_mille(req[0]),
                Milli::from_per_mille(req[1]),
                Milli::from_per_mille(req[2]),
            ];
            let m_cur = active_mask(availability);
            let coverage = phi(&r, availability, context, m_cur);
            let status = if coverage.0 >= theta.0 {
                CoverageStatus::Covered
            } else if coverage.0 > 0 {
                CoverageStatus::Partial
            } else {
                CoverageStatus::Uncovered
            };
            ClassifiedNode {
                status,
                class,
                req: r,
                phi: coverage,
            }
        }
    }
}

/// Test-only helper mirroring the printed Eq. (4) of the thesis (p. 38), which normalises over
/// the selected set `M`. It exists only to freeze the counterexample in tests; production code
/// never calls it (ADR-0036 P2).
#[cfg(test)]
#[must_use]
pub fn printed_eq4(r: &ReqVec, u: &Availability, k: &Context, m: ChannelMask) -> Frac16 {
    let mut denom: u128 = 0;
    let mut numer: u128 = 0;
    for channel in crate::units::Channel::ALL {
        let i = channel.index();
        if m.contains(channel) {
            let ri = u128::from(r[i].clamped_value());
            denom += ri;
            numer += ri * u128::from(u[i].clamped_value()) * u128::from(k[i].clamped_value());
        }
    }
    if denom == 0 {
        return Frac16::ZERO;
    }
    let q = round_half_up(
        numer * u128::from(ONE16),
        denom * u128::from(MILLI) * u128::from(MILLI),
    );
    Frac16(u16::try_from(q.min(u128::from(ONE16))).unwrap_or(ONE16))
}
