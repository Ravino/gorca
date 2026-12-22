// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration objective and exact small-set optimiser (ADR-0036 §3.5).
//!
//! `F(M) = (1/|V_pres|) * sum_{v in V_pres} phi(v, M) - lambda * |M|`, maximised over non-empty
//! `M subseteq M_cur`. `V_pres` (Covered nodes) is computed once under the current policy and
//! held fixed.
//!
//! * **A1** enumerates every non-empty subset (at most 7) and compares an exact integer score:
//!   `Score(M) = 1000 * sum phi_q16(v, M) - lambda_milli * |M| * n * 65535`, tie-break smaller
//!   `|M|`, then smaller subset bitmask. `O(2^3 * n * 3) <= 21n`, exact global optimum.
//! * **A2** is the separability oracle for the unrounded rational coverage:
//!   `M* = { m in M_cur | A_m > lambda }`, ties exclude `m`; if empty, `argmax_m A_m` with the
//!   smallest channel index. `A_m = (1/n) sum_v r_m u_m k_m / (10^6 R(v))` is evaluated with
//!   exact arbitrary-precision integers (no floating point).
//!
//! `M*` is diagnostic only and never changes channel settings.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::bignat::BigNat;
use crate::field::FieldSnapshot;
use crate::math::CoverageStatus;
use crate::tables::FieldParams;
use crate::units::{
    CHANNEL_COUNT, Channel, ChannelMask, Frac16, MAX_SUBSETS, Milli, active_mask, round_half_up,
};

/// Exact score of one candidate subset (A1).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SubsetScore {
    pub mask: ChannelMask,
    pub channels: u8,
    /// Sum of `phi_q16(v, M)` over `V_pres`.
    pub sum_phi_q16: u64,
    /// Mean coverage over `V_pres` in Frac16 (rounded half up, for diagnostics).
    pub mean_phi: Frac16,
    /// `1000 * sum_phi_q16 - lambda_milli * channels * n * 65535`.
    pub score: i128,
}

/// Fixed inline list of at most [`MAX_SUBSETS`] subset scores, in ascending mask order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SubsetScores {
    entries: [SubsetScore; MAX_SUBSETS],
    len: u8,
}

impl Default for SubsetScores {
    fn default() -> Self {
        Self {
            entries: [SubsetScore::default(); MAX_SUBSETS],
            len: 0,
        }
    }
}

impl SubsetScores {
    fn push(&mut self, score: SubsetScore) {
        let slot = usize::from(self.len);
        if slot < MAX_SUBSETS {
            self.entries[slot] = score;
            self.len += 1;
        }
    }

    /// Scores in ascending mask order.
    #[must_use]
    pub fn as_slice(&self) -> &[SubsetScore] {
        &self.entries[..usize::from(self.len)]
    }

    /// Number of candidate subsets evaluated.
    #[must_use]
    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    /// Whether no subset was evaluated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Iterator over candidate scores in ascending mask order.
    pub fn iter(&self) -> std::slice::Iter<'_, SubsetScore> {
        self.as_slice().iter()
    }
}

impl<'a> IntoIterator for &'a SubsetScores {
    type Item = &'a SubsetScore;
    type IntoIter = std::slice::Iter<'a, SubsetScore>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Per-channel diagnostic for the mean-normalised objective (A2), never spoken as a score.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChannelBenefit {
    pub channel: Channel,
    /// Whether the channel is in `M_cur` (`u_m > 0`).
    pub active: bool,
    /// `A_m` in per-mille rounded half up (`0..=1000`); `None` when inactive.
    pub a_milli: Option<u16>,
    /// `A_m * 2^32` rounded half up (exact rational computation); `None` when inactive.
    pub a_q32: Option<u64>,
    /// Signed per-mille margin `a_milli - lambda_milli`; `None` when inactive.
    pub margin_milli: Option<i16>,
    /// Exact comparison `A_m > lambda`; `None` when inactive.
    pub exceeds_lambda: Option<bool>,
}

/// Result of [`select_configuration`] (diagnostic only).
#[allow(
    clippy::large_enum_variant,
    reason = "diagnostic carries at most 7 inline subset scores; copying it is cold"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigDiag {
    /// At least one presentable node and one active channel.
    Computed {
        /// A1 exact integer optimum (used in 0.6.0 diagnostics).
        best: ChannelMask,
        /// A2 exact rational threshold-rule optimum (oracle for comparison).
        a2_best: ChannelMask,
        /// Every non-empty subset of `M_cur` in ascending mask order.
        subsets: SubsetScores,
        /// Per-channel A2 diagnostics in channel order.
        benefits: [ChannelBenefit; CHANNEL_COUNT],
    },
    /// `M_cur` is non-empty but `V_pres` (Covered nodes) is empty.
    NoPresentable,
    /// No output channel is active (`M_cur` empty).
    NoChannels,
}

impl ConfigDiag {
    /// Best A1 mask, when computed.
    #[must_use]
    pub const fn best(&self) -> Option<ChannelMask> {
        match self {
            ConfigDiag::Computed { best, .. } => Some(*best),
            ConfigDiag::NoPresentable | ConfigDiag::NoChannels => None,
        }
    }

    /// Best A2 oracle mask, when computed.
    #[must_use]
    pub const fn a2_best(&self) -> Option<ChannelMask> {
        match self {
            ConfigDiag::Computed { a2_best, .. } => Some(*a2_best),
            ConfigDiag::NoPresentable | ConfigDiag::NoChannels => None,
        }
    }

    /// Per-channel benefits, when computed.
    #[must_use]
    pub const fn benefits(&self) -> Option<&[ChannelBenefit; CHANNEL_COUNT]> {
        match self {
            ConfigDiag::Computed { benefits, .. } => Some(benefits),
            ConfigDiag::NoPresentable | ConfigDiag::NoChannels => None,
        }
    }
}

struct RationalOutcome {
    /// Common-denominator numerators of `sum_v r_m u_m k_m / R(v)` for each channel.
    numerators: [BigNat; CHANNEL_COUNT],
    common_denominator: BigNat,
    presentable: u32,
    lambda_milli: u16,
}

fn availability_from_meta(field: &FieldSnapshot) -> [Milli; CHANNEL_COUNT] {
    [
        Milli::from_per_mille(field.meta.availability[0]),
        Milli::from_per_mille(field.meta.availability[1]),
        Milli::from_per_mille(field.meta.availability[2]),
    ]
}

fn context_from_meta(field: &FieldSnapshot) -> [Milli; CHANNEL_COUNT] {
    [
        Milli::from_per_mille(field.meta.context[0]),
        Milli::from_per_mille(field.meta.context[1]),
        Milli::from_per_mille(field.meta.context[2]),
    ]
}

enum RationalStop {
    NoChannels,
    NoPresentable,
}

fn rational_outcome(
    field: &FieldSnapshot,
    lambda_milli: u16,
) -> Result<RationalOutcome, RationalStop> {
    let availability = availability_from_meta(field);
    let context = context_from_meta(field);
    let m_cur = active_mask(&availability);
    if m_cur.is_empty() {
        return Err(RationalStop::NoChannels);
    }
    let n = field.summary.covered.len();
    if n == 0 {
        return Err(RationalStop::NoPresentable);
    }
    // Group nodes by their requirement sum R(v) so the common denominator is a product over
    // distinct R values (at most 3000), not over all nodes.
    let mut grouped: BTreeMap<u16, [u64; CHANNEL_COUNT]> = BTreeMap::new();
    for &index in field.summary.covered.iter() {
        let Some(node) = field.node(index) else {
            continue;
        };
        let r = node.req_vec();
        let r_sum: u16 = r
            .iter()
            .map(|v| v.clamped_value())
            .fold(0u16, u16::saturating_add);
        if r_sum == 0 {
            continue;
        }
        let entry = grouped.entry(r_sum).or_insert([0; CHANNEL_COUNT]);
        for (m, slot) in entry.iter_mut().enumerate() {
            let term = u64::from(r[m].clamped_value())
                * u64::from(availability[m].clamped_value())
                * u64::from(context[m].clamped_value());
            *slot = slot.saturating_add(term);
        }
    }
    let mut numerators: [BigNat; CHANNEL_COUNT] = std::array::from_fn(|_| BigNat::default());
    let mut denominator = BigNat::from_u64(1);
    for (r_sum, sums) in grouped {
        let old_denominator = denominator.clone();
        for (m, numerator) in numerators.iter_mut().enumerate() {
            let mut scaled = numerator.mul_small(u64::from(r_sum));
            let term = old_denominator.mul_small(sums[m]);
            scaled.add_assign(&term);
            *numerator = scaled;
        }
        denominator = old_denominator.mul_small(u64::from(r_sum));
    }
    let presentable = u32::try_from(n).unwrap_or(u32::MAX);
    Ok(RationalOutcome {
        numerators,
        common_denominator: denominator,
        presentable,
        lambda_milli,
    })
}

fn compute_benefits(
    outcome: &RationalOutcome,
    m_cur: ChannelMask,
) -> [ChannelBenefit; CHANNEL_COUNT] {
    let n = u64::from(outcome.presentable).max(1);
    // A_m > lambda  <=>  P_m > Q * (lambda_milli * n * 1000).
    let threshold_factor = u64::from(outcome.lambda_milli)
        .saturating_mul(n)
        .saturating_mul(1000);
    let threshold = outcome.common_denominator.mul_small(threshold_factor);
    let denom = outcome
        .common_denominator
        .mul_small(n.saturating_mul(1_000_000));
    std::array::from_fn(|m| {
        let channel = Channel::ALL[m];
        let active = m_cur.contains(channel);
        if !active {
            return ChannelBenefit {
                channel,
                active: false,
                a_milli: None,
                a_q32: None,
                margin_milli: None,
                exceeds_lambda: None,
            };
        }
        let p = &outcome.numerators[m];
        let exceeds = p.cmp(&threshold) == Ordering::Greater;
        let a_milli = p.mul_small(1000).round_half_up_div_u64(&denom).min(1000) as u16;
        let a_q32 = p
            .mul_small(1u64 << 32)
            .round_half_up_div_u64(&denom)
            .min(1u64 << 32);
        let margin =
            i16::try_from(i32::from(a_milli) - i32::from(outcome.lambda_milli)).unwrap_or(0);
        ChannelBenefit {
            channel,
            active: true,
            a_milli: Some(a_milli),
            a_q32: Some(a_q32),
            margin_milli: Some(margin),
            exceeds_lambda: Some(exceeds),
        }
    })
}

fn a2_mask(outcome: &RationalOutcome, benefits: &[ChannelBenefit; CHANNEL_COUNT]) -> ChannelMask {
    let mut mask = ChannelMask::EMPTY;
    let mut any = false;
    for benefit in benefits {
        if benefit.active && benefit.exceeds_lambda == Some(true) {
            mask = mask.with(benefit.channel);
            any = true;
        }
    }
    if any {
        return mask;
    }
    // All active A_m <= lambda: choose argmax_m A_m, smallest channel index on ties.
    let mut best_channel: Option<Channel> = None;
    let mut best_numerator: Option<&BigNat> = None;
    for benefit in benefits {
        if !benefit.active {
            continue;
        }
        let p = &outcome.numerators[benefit.channel.index()];
        let better = match best_numerator {
            None => true,
            Some(current) => p.cmp(current) == Ordering::Greater,
        };
        if better {
            best_channel = Some(benefit.channel);
            best_numerator = Some(p);
        }
    }
    best_channel.map_or(ChannelMask::EMPTY, ChannelMask::single)
}

/// `select_configuration` (ADR-0036 §3.5): A1 exact integer enumeration of every non-empty
/// subset of `M_cur` with deterministic tie-breaking, plus the A2 rational oracle and
/// per-channel diagnostic. Diagnostic only; never modifies channel settings.
#[must_use]
pub fn select_configuration(field: &FieldSnapshot, params: &FieldParams) -> ConfigDiag {
    let effective = params.sanitized();
    let lambda_milli = effective.lambda.clamped_value();
    let outcome = match rational_outcome(field, lambda_milli) {
        Ok(outcome) => outcome,
        Err(RationalStop::NoChannels) => return ConfigDiag::NoChannels,
        Err(RationalStop::NoPresentable) => return ConfigDiag::NoPresentable,
    };
    let availability = availability_from_meta(field);
    let context = context_from_meta(field);
    let m_cur = active_mask(&availability);
    let n = field.summary.covered.len();
    let n_u64 = u64::try_from(n).unwrap_or(u64::MAX);

    let mut subsets = SubsetScores::default();
    let mut best: Option<SubsetScore> = None;
    for raw_mask in 1u8..=ChannelMask::ALL.bits() {
        let mask = ChannelMask::from_bits(raw_mask);
        if mask.bits() & m_cur.bits() != mask.bits() {
            continue;
        }
        let channels = mask.count();
        let mut sum_phi: u64 = 0;
        for &index in field.summary.covered.iter() {
            let Some(node) = field.node(index) else {
                continue;
            };
            let value = crate::field::node_phi_under(node, availability, context, mask).0;
            sum_phi = sum_phi.saturating_add(u64::from(value));
        }
        let mean_phi = Frac16(
            u16::try_from(round_half_up(u128::from(sum_phi), u128::from(n_u64)))
                .unwrap_or(u16::MAX),
        );
        let score = 1000i128 * i128::from(sum_phi)
            - i128::from(lambda_milli) * i128::from(channels) * i128::from(n_u64) * 65535;
        let candidate = SubsetScore {
            mask,
            channels,
            sum_phi_q16: sum_phi,
            mean_phi,
            score,
        };
        subsets.push(candidate);
        let replace = match best {
            None => true,
            Some(current) => {
                score > current.score
                    || (score == current.score
                        && (channels < current.channels
                            || (channels == current.channels && mask.bits() < current.mask.bits())))
            }
        };
        if replace {
            best = Some(candidate);
        }
    }
    let benefits = compute_benefits(&outcome, m_cur);
    let a2_best = a2_mask(&outcome, &benefits);
    let best = match best {
        Some(best) => best.mask,
        None => return ConfigDiag::NoChannels,
    };
    ConfigDiag::Computed {
        best,
        a2_best,
        subsets,
        benefits,
    }
}

/// A2 oracle only: exact rational threshold rule `M* = { m in M_cur | A_m > lambda }`, or
/// `argmax_m A_m` with smallest channel index when it would be empty (ADR-0036 §3.5).
#[must_use]
pub fn select_configuration_a2(field: &FieldSnapshot, params: &FieldParams) -> Option<ChannelMask> {
    match select_configuration(field, params) {
        ConfigDiag::Computed { a2_best, .. } => Some(a2_best),
        ConfigDiag::NoPresentable | ConfigDiag::NoChannels => None,
    }
}

/// Whether a node status can participate as a source of an alternative query.
#[must_use]
pub fn has_alternative_status(status: CoverageStatus) -> bool {
    matches!(status, CoverageStatus::Partial | CoverageStatus::Uncovered)
}
