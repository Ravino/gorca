// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict truth separation invariant helper (ADR-0037 §3.1, Proposition A).
//!
//! Backend fusion weights always sum to 1 over available views, independent of which views are
//! missing, while fixed-denominator coverage `phi` decreases when requirements are unavailable.
//! `gorca-content` has no dependency on `gorca-represent` or `gorca-graph` and exposes no
//! conversion from backend outputs into `req.v1`, `phi`, `psi`, `status`, `M*`, `alt_target` or
//! `gorca.field.v1`; every [`BackendOutput`] reports `feeds_truth() == false`.

use crate::views::View;

/// Version of the Proposition A invariant helper.
pub const TRUTH_SEPARATION_VERSION: &str = "prop-a.v1";

/// Every kind of value the content backend produces. None may feed the presentation field.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BackendOutput {
    /// Observed/available view mask.
    ViewMask,
    /// Normalised fusion weights.
    FusionWeight,
    /// Fused D=512 vector.
    FusedVector,
    /// Quantised or fused similarity.
    Similarity,
    /// Enrichment inferred-view mask.
    InferredMask,
    /// Semantic-alternative score (0.7c helper only).
    SemanticAlternativeScore,
    /// Related ranking indices.
    RelatedRank,
}

impl BackendOutput {
    /// All backend output kinds.
    pub const ALL: [BackendOutput; 7] = [
        BackendOutput::ViewMask,
        BackendOutput::FusionWeight,
        BackendOutput::FusedVector,
        BackendOutput::Similarity,
        BackendOutput::InferredMask,
        BackendOutput::SemanticAlternativeScore,
        BackendOutput::RelatedRank,
    ];

    /// Whether this backend output may feed `req.v1`, `phi`, `psi`, `status`, `M*`,
    /// `alt_target`, user availability, `SemEntry`/facts or `gorca.field.v1`. Always false.
    #[must_use]
    pub const fn feeds_truth(self) -> bool {
        match self {
            BackendOutput::ViewMask
            | BackendOutput::FusionWeight
            | BackendOutput::FusedVector
            | BackendOutput::Similarity
            | BackendOutput::InferredMask
            | BackendOutput::SemanticAlternativeScore
            | BackendOutput::RelatedRank => false,
        }
    }

    /// Stable internal name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            BackendOutput::ViewMask => "view_mask",
            BackendOutput::FusionWeight => "fusion_weight",
            BackendOutput::FusedVector => "fused_vector",
            BackendOutput::Similarity => "similarity",
            BackendOutput::InferredMask => "inferred_mask",
            BackendOutput::SemanticAlternativeScore => "semantic_alternative_score",
            BackendOutput::RelatedRank => "related_rank",
        }
    }
}

/// A violation of the renormalisation invariant checked by [`check_proposition_a`].
#[derive(Clone, Debug, PartialEq)]
pub enum TruthViolation {
    /// The mask was empty or had bits outside the five views.
    InvalidMask,
    /// A present view had a non-positive or non-finite weight.
    InvalidPresentWeight(View),
    /// An absent view had a non-zero weight.
    NonZeroAbsent(View),
    /// The present weights did not sum to one within tolerance.
    SumNotOne(f64),
}

/// Check the Proposition A renormalisation invariant for fusion weights:
/// absent views weigh exactly `0.0`, present views are positive and finite, and present weights
/// sum to `1.0` within `tolerance`.
///
/// # Errors
/// Returns the first [`TruthViolation`].
pub fn check_proposition_a(
    mask: u8,
    weights: &[f64; crate::views::VIEW_COUNT],
    tolerance: f64,
) -> Result<(), TruthViolation> {
    if mask == 0
        || mask & !crate::views::ALL_VIEWS_MASK != 0
        || !tolerance.is_finite()
        || tolerance < 0.0
    {
        return Err(TruthViolation::InvalidMask);
    }
    let mut sum = 0.0f64;
    for view in View::ALL {
        let w = weights[view.index()];
        if mask & view.bit() == 0 {
            if w != 0.0 {
                return Err(TruthViolation::NonZeroAbsent(view));
            }
        } else {
            if !w.is_finite() || w <= 0.0 {
                return Err(TruthViolation::InvalidPresentWeight(view));
            }
            sum += w;
        }
    }
    if (sum - 1.0).abs() > tolerance {
        return Err(TruthViolation::SumNotOne(sum));
    }
    Ok(())
}
