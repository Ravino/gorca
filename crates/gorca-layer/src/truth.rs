// SPDX-License-Identifier: GPL-3.0-or-later
//! Truth-separation invariant helpers (ADR-0039 LC-2, §3.1, §3.6; extends ADR-0037
//! Proposition A).
//!
//! L3 content, L5 experience, L5b map and weight-pack outputs are advisory: they may never be
//! written into `SemEntry`/FUSE/facts, `NodeField`/`FieldSnapshot`, `phi`, `psi`, `status`,
//! `alt_target`, `M*`, the field export or a GV snapshot. Only the owning truth layers may
//! write those surfaces, and only L4 may write the presentation-field surface.

use serde::{Deserialize, Serialize};

use crate::layer::LayerKind;

/// Version of the extended truth-separation invariant helper.
pub const TRUTH_SEPARATION_VERSION: &str = "layer.prop-a.v1";

/// Classification of an output.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputClass {
    Truth,
    Advisory,
    OutputIntent,
}

/// Truth surfaces owned by the deterministic pipeline (never written by advisory layers).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruthSurface {
    SemEntry,
    Fuse,
    Fact,
    GraphSnapshot,
    NodeField,
    FieldSnapshot,
    Phi,
    Psi,
    Status,
    AltTarget,
    MStar,
}

impl TruthSurface {
    /// Every truth surface.
    pub const ALL: [TruthSurface; 11] = [
        TruthSurface::SemEntry,
        TruthSurface::Fuse,
        TruthSurface::Fact,
        TruthSurface::GraphSnapshot,
        TruthSurface::NodeField,
        TruthSurface::FieldSnapshot,
        TruthSurface::Phi,
        TruthSurface::Psi,
        TruthSurface::Status,
        TruthSurface::AltTarget,
        TruthSurface::MStar,
    ];

    /// Stable diagnostic name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            TruthSurface::SemEntry => "sem_entry",
            TruthSurface::Fuse => "fuse",
            TruthSurface::Fact => "fact",
            TruthSurface::GraphSnapshot => "graph_snapshot",
            TruthSurface::NodeField => "node_field",
            TruthSurface::FieldSnapshot => "field_snapshot",
            TruthSurface::Phi => "phi",
            TruthSurface::Psi => "psi",
            TruthSurface::Status => "status",
            TruthSurface::AltTarget => "alt_target",
            TruthSurface::MStar => "m_star",
        }
    }

    /// Every truth surface is `Truth`.
    #[must_use]
    pub const fn class(self) -> OutputClass {
        match self {
            TruthSurface::SemEntry
            | TruthSurface::Fuse
            | TruthSurface::Fact
            | TruthSurface::GraphSnapshot
            | TruthSurface::NodeField
            | TruthSurface::FieldSnapshot
            | TruthSurface::Phi
            | TruthSurface::Psi
            | TruthSurface::Status
            | TruthSurface::AltTarget
            | TruthSurface::MStar => OutputClass::Truth,
        }
    }
}

/// Advisory outputs of the L3 content backend.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentOutput {
    ViewMask,
    FusionWeight,
    FusedVector,
    Similarity,
    InferredMask,
    SemanticAlternativeScore,
    RelatedRank,
}

impl ContentOutput {
    pub const ALL: [ContentOutput; 7] = [
        ContentOutput::ViewMask,
        ContentOutput::FusionWeight,
        ContentOutput::FusedVector,
        ContentOutput::Similarity,
        ContentOutput::InferredMask,
        ContentOutput::SemanticAlternativeScore,
        ContentOutput::RelatedRank,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ContentOutput::ViewMask => "view_mask",
            ContentOutput::FusionWeight => "fusion_weight",
            ContentOutput::FusedVector => "fused_vector",
            ContentOutput::Similarity => "similarity",
            ContentOutput::InferredMask => "inferred_mask",
            ContentOutput::SemanticAlternativeScore => "semantic_alternative_score",
            ContentOutput::RelatedRank => "related_rank",
        }
    }
}

/// Advisory outputs of the L5b map layer.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapOutput {
    Layout,
    Cell,
    Membership,
    MemberLabel,
    DistanceBucket,
    CellCount,
}

impl MapOutput {
    pub const ALL: [MapOutput; 6] = [
        MapOutput::Layout,
        MapOutput::Cell,
        MapOutput::Membership,
        MapOutput::MemberLabel,
        MapOutput::DistanceBucket,
        MapOutput::CellCount,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            MapOutput::Layout => "layout",
            MapOutput::Cell => "cell",
            MapOutput::Membership => "membership",
            MapOutput::MemberLabel => "member_label",
            MapOutput::DistanceBucket => "distance_bucket",
            MapOutput::CellCount => "cell_count",
        }
    }
}

/// Advisory outputs of the L5 experience layer.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceOutput {
    OrderedCommands,
    ScoresMilli,
    ReasonCodes,
    HeuristicAggregates,
    CellCounts,
    ModelPrediction,
    ModelWeights,
}

impl ExperienceOutput {
    pub const ALL: [ExperienceOutput; 7] = [
        ExperienceOutput::OrderedCommands,
        ExperienceOutput::ScoresMilli,
        ExperienceOutput::ReasonCodes,
        ExperienceOutput::HeuristicAggregates,
        ExperienceOutput::CellCounts,
        ExperienceOutput::ModelPrediction,
        ExperienceOutput::ModelWeights,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ExperienceOutput::OrderedCommands => "ordered_commands",
            ExperienceOutput::ScoresMilli => "scores_milli",
            ExperienceOutput::ReasonCodes => "reason_codes",
            ExperienceOutput::HeuristicAggregates => "heuristic_aggregates",
            ExperienceOutput::CellCounts => "cell_counts",
            ExperienceOutput::ModelPrediction => "model_prediction",
            ExperienceOutput::ModelWeights => "model_weights",
        }
    }
}

/// Advisory outputs of a `gorca.weights.v1` pack.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WeightsOutput {
    Projection,
    FusionLogit,
    EnrichmentBeta,
    Attention,
    SimilarityThreshold,
}

impl WeightsOutput {
    pub const ALL: [WeightsOutput; 5] = [
        WeightsOutput::Projection,
        WeightsOutput::FusionLogit,
        WeightsOutput::EnrichmentBeta,
        WeightsOutput::Attention,
        WeightsOutput::SimilarityThreshold,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            WeightsOutput::Projection => "projection",
            WeightsOutput::FusionLogit => "fusion_logit",
            WeightsOutput::EnrichmentBeta => "enrichment_beta",
            WeightsOutput::Attention => "attention",
            WeightsOutput::SimilarityThreshold => "similarity_threshold",
        }
    }
}

/// Every advisory output kind produced by L3/L5/L5b or a learned weight pack.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "family", content = "kind", rename_all = "snake_case")]
pub enum AdvisoryOutput {
    Content(ContentOutput),
    Map(MapOutput),
    Experience(ExperienceOutput),
    Weights(WeightsOutput),
}

impl AdvisoryOutput {
    /// Stable diagnostic name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            AdvisoryOutput::Content(c) => c.name(),
            AdvisoryOutput::Map(m) => m.name(),
            AdvisoryOutput::Experience(e) => e.name(),
            AdvisoryOutput::Weights(w) => w.name(),
        }
    }

    /// Output class: always `Advisory`.
    #[must_use]
    pub const fn class(self) -> OutputClass {
        match self {
            AdvisoryOutput::Content(_)
            | AdvisoryOutput::Map(_)
            | AdvisoryOutput::Experience(_)
            | AdvisoryOutput::Weights(_) => OutputClass::Advisory,
        }
    }

    /// Advisory outputs never feed truth. Always `false`, exhaustively checked.
    #[must_use]
    pub const fn feeds_truth(self) -> bool {
        match self {
            AdvisoryOutput::Content(_)
            | AdvisoryOutput::Map(_)
            | AdvisoryOutput::Experience(_)
            | AdvisoryOutput::Weights(_) => false,
        }
    }

    /// Every advisory output (deterministic order: content, map, experience, weights).
    #[must_use]
    pub fn all() -> Vec<AdvisoryOutput> {
        let mut out = Vec::with_capacity(25);
        out.extend(
            ContentOutput::ALL
                .iter()
                .map(|&k| AdvisoryOutput::Content(k)),
        );
        out.extend(MapOutput::ALL.iter().map(|&k| AdvisoryOutput::Map(k)));
        out.extend(
            ExperienceOutput::ALL
                .iter()
                .map(|&k| AdvisoryOutput::Experience(k)),
        );
        out.extend(
            WeightsOutput::ALL
                .iter()
                .map(|&k| AdvisoryOutput::Weights(k)),
        );
        out
    }
}

/// A truth-separation violation.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruthViolation {
    /// An advisory output was attributed to a layer that does not produce it.
    AdvisoryFromLayer {
        kind: LayerKind,
        output: AdvisoryOutput,
    },
    /// An advisory output claimed write access to a truth surface.
    AdvisoryClaimsTruth {
        output: AdvisoryOutput,
        surface: TruthSurface,
    },
    /// A layer tried to write a truth surface it does not own.
    DisallowedTruthWriter {
        kind: LayerKind,
        surface: TruthSurface,
    },
}

/// Whether `kind` may write `surface` (exhaustive over every layer kind and surface).
#[must_use]
pub const fn may_write_truth(kind: LayerKind, surface: TruthSurface) -> bool {
    match kind {
        LayerKind::Source => matches!(surface, TruthSurface::Fact),
        LayerKind::Ingestion => matches!(
            surface,
            TruthSurface::SemEntry | TruthSurface::Fuse | TruthSurface::Fact
        ),
        LayerKind::Snapshot => matches!(surface, TruthSurface::GraphSnapshot),
        LayerKind::Field => matches!(
            surface,
            TruthSurface::NodeField
                | TruthSurface::FieldSnapshot
                | TruthSurface::Phi
                | TruthSurface::Psi
                | TruthSurface::Status
                | TruthSurface::AltTarget
                | TruthSurface::MStar
        ),
        LayerKind::Content
        | LayerKind::Experience
        | LayerKind::Map
        | LayerKind::Presentation
        | LayerKind::Output => false,
    }
}

/// Check that `kind` may write `surface`.
///
/// # Errors
/// Returns [`TruthViolation::DisallowedTruthWriter`].
pub fn check_truth_write(kind: LayerKind, surface: TruthSurface) -> Result<(), TruthViolation> {
    if may_write_truth(kind, surface) {
        Ok(())
    } else {
        Err(TruthViolation::DisallowedTruthWriter { kind, surface })
    }
}

/// Check that `kind` may produce the advisory output.
///
/// # Errors
/// Returns [`TruthViolation::AdvisoryFromLayer`].
pub fn check_advisory_origin(
    kind: LayerKind,
    output: AdvisoryOutput,
) -> Result<(), TruthViolation> {
    let allowed = match kind {
        LayerKind::Content => matches!(
            output,
            AdvisoryOutput::Content(_) | AdvisoryOutput::Weights(_)
        ),
        LayerKind::Map => matches!(output, AdvisoryOutput::Map(_)),
        LayerKind::Experience => matches!(output, AdvisoryOutput::Experience(_)),
        LayerKind::Source
        | LayerKind::Ingestion
        | LayerKind::Snapshot
        | LayerKind::Field
        | LayerKind::Presentation
        | LayerKind::Output => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(TruthViolation::AdvisoryFromLayer { kind, output })
    }
}

/// Full truth-separation check for an advisory output and any truth surfaces it claims to
/// write: the origin must own the advisory output and the claim list must be empty.
///
/// # Errors
/// Returns the first truth-separation violation.
pub fn check_truth_separation(
    kind: LayerKind,
    output: AdvisoryOutput,
    claimed_truth_writers: &[TruthSurface],
) -> Result<(), TruthViolation> {
    check_advisory_origin(kind, output)?;
    if let Some(&surface) = claimed_truth_writers.first() {
        return Err(TruthViolation::AdvisoryClaimsTruth { output, surface });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_advisory_output_feeds_truth() {
        let all = AdvisoryOutput::all();
        assert_eq!(all.len(), 25);
        for output in all {
            assert_eq!(output.class(), OutputClass::Advisory);
            assert!(!output.feeds_truth(), "{output:?}");
            for surface in TruthSurface::ALL {
                assert_eq!(surface.class(), OutputClass::Truth);
                assert!(surface.name().len() <= 32);
                assert!(
                    check_truth_separation(
                        LayerKind::Content,
                        AdvisoryOutput::Weights(WeightsOutput::Projection),
                        &[surface]
                    )
                    .is_err()
                );
            }
            assert!(!output.name().is_empty());
        }
    }

    #[test]
    fn only_owning_truth_layers_write_truth_surfaces() {
        for kind in LayerKind::ALL {
            for surface in TruthSurface::ALL {
                let result = check_truth_write(kind, surface);
                let allowed = matches!(
                    (kind, surface),
                    (LayerKind::Source, TruthSurface::Fact)
                        | (
                            LayerKind::Ingestion,
                            TruthSurface::SemEntry | TruthSurface::Fuse | TruthSurface::Fact
                        )
                        | (LayerKind::Snapshot, TruthSurface::GraphSnapshot)
                        | (
                            LayerKind::Field,
                            TruthSurface::NodeField
                                | TruthSurface::FieldSnapshot
                                | TruthSurface::Phi
                                | TruthSurface::Psi
                                | TruthSurface::Status
                                | TruthSurface::AltTarget
                                | TruthSurface::MStar
                        )
                );
                assert_eq!(result.is_ok(), allowed, "{kind:?} -> {surface:?}");
                if !allowed {
                    assert_eq!(
                        result,
                        Err(TruthViolation::DisallowedTruthWriter { kind, surface })
                    );
                }
            }
        }
        for kind in [LayerKind::Content, LayerKind::Experience, LayerKind::Map] {
            for surface in TruthSurface::ALL {
                assert!(!may_write_truth(kind, surface), "{kind:?} -> {surface:?}");
            }
        }
    }

    #[test]
    fn advisory_origin_checks_every_family() {
        for output in AdvisoryOutput::all() {
            let allowed_kind = match output {
                AdvisoryOutput::Content(_) | AdvisoryOutput::Weights(_) => LayerKind::Content,
                AdvisoryOutput::Map(_) => LayerKind::Map,
                AdvisoryOutput::Experience(_) => LayerKind::Experience,
            };
            assert_eq!(check_advisory_origin(allowed_kind, output), Ok(()));
            for kind in LayerKind::ALL {
                if kind != allowed_kind {
                    assert_eq!(
                        check_advisory_origin(kind, output),
                        Err(TruthViolation::AdvisoryFromLayer { kind, output }),
                        "{kind:?} with {output:?}"
                    );
                }
            }
            assert_eq!(check_truth_separation(allowed_kind, output, &[]), Ok(()));
            assert_eq!(
                check_truth_separation(allowed_kind, output, &[TruthSurface::Phi]),
                Err(TruthViolation::AdvisoryClaimsTruth {
                    output,
                    surface: TruthSurface::Phi
                })
            );
        }
    }
}
