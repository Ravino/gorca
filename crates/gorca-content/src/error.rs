// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed fail-closed errors of the content math.

use std::fmt;

use crate::similarity::SpaceId;
use crate::views::View;

/// Error returned by content-backend operations. Every failure leaves no partial result
/// behind and never guesses a threshold or weight.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentError {
    /// A view mask was zero or had bits outside the five views.
    InvalidMask,
    /// A view mask bit and its vector slot disagreed, or a dimension was wrong.
    InvalidVector(View),
    /// A view vector contained a non-finite value or was all zero.
    NonFiniteVector,
    /// Fusion priors were zero for a present view, above 1000, or the table was invalid.
    InvalidPriors,
    /// Similarity parameters were out of range.
    InvalidParams,
    /// The requested similarity space has no calibrated entry (fail closed).
    Uncalibrated(SpaceId),
    /// The graph would exceed the bounded node/edge limit.
    TooManyNodes,
    /// Cooperative cancellation was observed.
    Cancelled,
    /// Enrichment parameters or the fused input were invalid.
    InvalidEnrich,
    /// Only one enrichment hop is supported in 0.7.
    UnsupportedHops,
    /// Ranking parameters were invalid.
    InvalidRanking,
    /// A floating-point formatting/export error occurred.
    Export,
    /// Hierarchy inputs were invalid or exceeded deterministic bounds.
    InvalidHierarchy,
    /// Gist scope/length inputs were invalid or exceeded deterministic bounds.
    InvalidGist,
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMask => f.write_str("invalid view mask"),
            Self::InvalidVector(view) => write!(f, "invalid vector for view {view:?}"),
            Self::NonFiniteVector => f.write_str("non-finite or zero view vector"),
            Self::InvalidPriors => f.write_str("invalid fusion parameters"),
            Self::InvalidParams => f.write_str("invalid similarity parameters"),
            Self::Uncalibrated(space) => write!(f, "similarity space {space:?} is not calibrated"),
            Self::TooManyNodes => f.write_str("graph node count exceeds the bounded limit"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::InvalidEnrich => f.write_str("invalid enrichment input"),
            Self::UnsupportedHops => f.write_str("unsupported enrichment hop count"),
            Self::InvalidRanking => f.write_str("invalid ranking parameters"),
            Self::Export => f.write_str("export formatting failed"),
            Self::InvalidHierarchy => f.write_str("invalid hierarchy parameters or input"),
            Self::InvalidGist => f.write_str("invalid gist parameters or input"),
        }
    }
}

impl std::error::Error for ContentError {}
