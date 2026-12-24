// SPDX-License-Identifier: GPL-3.0-or-later
//! Policy contract and explain types of ADR-0039 §4.

use gorca_layer::HashedScopeKey;
use smallvec::SmallVec;

/// Command code supplied by the caller's command table (closed u16 space).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct CmdCode(pub u16);

/// Stable policy id ("baseline", "heur.v1", "gru.v1").
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct PolicyId(pub &'static str);

impl PolicyId {
    /// The id string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Version triple of a policy implementation, recorded in explain/checkpoints.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct PolicyVersion {
    /// Policy id.
    pub id: PolicyId,
    /// Table/feature version string.
    pub table_version: &'static str,
    /// Feature schema version.
    pub schema: u16,
}

/// Contribution bit: static prior/context order.
pub const REASON_PRIOR: u8 = 1 << 0;
/// Contribution bit: frequency norm.
pub const REASON_FREQ: u8 = 1 << 1;
/// Contribution bit: recency norm.
pub const REASON_RECENCY: u8 = 1 << 2;
/// Contribution bit: transition count norm.
pub const REASON_TRANSITION: u8 = 1 << 3;
/// Contribution bit: outcome distribution norm.
pub const REASON_OUTCOME: u8 = 1 << 4;
/// Contribution bit: online recurrent model prediction (ADR-0039 §4.3).
pub const REASON_MODEL: u8 = 1 << 5;

/// One explainable input feature attribution of the recurrent model (integer codes only, no
/// raw content and no spoken scores).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeatureAttribution {
    /// Closed feature code `(field << 8) | bucket`.
    pub feature_code: u16,
    /// Feature field index (see `features::FeatureField`).
    pub field: u8,
    /// Coarse bucket within the field.
    pub bucket: u16,
    /// Signed contribution of this field to the chosen candidate score, in milli units.
    pub weight_milli: i32,
}

/// Model-specific part of an explain record (ADR-0039 §3.6): top contributing input feature
/// codes and the linear readout weight of the chosen command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelExplain {
    /// Chosen candidate command (top of the blended order).
    pub chosen: CmdCode,
    /// Top input feature attributions, largest absolute contribution first.
    pub top_features: SmallVec<[FeatureAttribution; 4]>,
    /// Linear readout bias of the chosen command in milli units.
    pub head_bias_milli: i32,
    /// Raw linear readout score of the chosen command in milli units (diagnostics only).
    pub head_score_milli: i32,
    /// Observed transitions used by the model so far.
    pub observations: u64,
    /// Shrinkage weight `w = n / (n + k)` in milli units.
    pub shrinkage_milli: i32,
}

/// Closed reason vocabulary bit set.
pub type ReasonContribution = u8;

/// Ordered prediction over the caller-supplied candidates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Prediction {
    /// Command order after ranking.
    pub order: SmallVec<[CmdCode; 16]>,
    /// Integer milli scores aligned with `order` (never spoken).
    pub scores_milli: SmallVec<[i32; 16]>,
    /// Which contributions were non-zero.
    pub reason_codes: u8,
}

/// Explain contribution of one candidate (no raw text, no scores spoken).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExplainItem {
    /// Candidate command.
    pub command: CmdCode,
    /// Static prior contribution.
    pub prior: i32,
    /// Normalized frequency contribution (0..=1000).
    pub freq_norm: i32,
    /// Normalized recency contribution (0..=1000).
    pub recency_norm: i32,
    /// Normalized transition contribution (0..=1000).
    pub trans_norm: i32,
    /// Normalized outcome contribution (0..=1000).
    pub outcome_norm: i32,
    /// Total integer milli score.
    pub score_milli: i32,
    /// Coarse frequency bucket (0..=10).
    pub freq_bucket: u8,
    /// Age bucket in days (0..=60), absent when no command history exists.
    pub recency_bucket: Option<u8>,
    /// Raw transition count `prev_command -> command`.
    pub transition_count: u32,
    /// User's own outcome split for this command: `[activate/advance, repeat/skip]`.
    pub outcome_split: [u16; 2],
}

/// Closed explain record for one context/candidate set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExplainRecord {
    /// Policy id.
    pub policy: PolicyId,
    /// Policy version.
    pub version: PolicyVersion,
    /// Scope tag.
    pub scope: HashedScopeKey,
    /// Injected coarse day bucket.
    pub day: u32,
    /// Per-candidate contributions in ranked order.
    pub items: SmallVec<[ExplainItem; 16]>,
    /// Aggregate contribution bits.
    pub reason_codes: u8,
    /// Model attribution when the recurrent model produced this record.
    pub model: Option<ModelExplain>,
}

/// Experience policy contract (ADR-0039 §4). Implementations produce only an ordering over
/// caller-supplied candidates, never speech or truth fields.
pub trait ExperiencePolicy {
    /// Stable implementation id.
    fn id(&self) -> PolicyId;
    /// Implementation/table version.
    fn version(&self) -> PolicyVersion;
    /// Rank candidates. `None` means "no stage enabled; use static command order".
    fn rank(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> Option<Prediction>;
    /// Explain the ranking with closed contribution records.
    fn explain(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> ExplainRecord;
}

/// Baseline policy: never produces its own ordering (`rank` returns `None`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BaselinePolicy;

impl ExperiencePolicy for BaselinePolicy {
    fn id(&self) -> PolicyId {
        PolicyId("baseline")
    }

    fn version(&self) -> PolicyVersion {
        PolicyVersion {
            id: self.id(),
            table_version: "baseline.v1",
            schema: 1,
        }
    }

    fn rank(&self, _ctx: &ContextFeatures, _candidates: &[CmdCode]) -> Option<Prediction> {
        None
    }

    fn explain(&self, ctx: &ContextFeatures, _candidates: &[CmdCode]) -> ExplainRecord {
        ExplainRecord {
            policy: self.id(),
            version: self.version(),
            scope: ctx.scope,
            day: ctx.day,
            items: SmallVec::new(),
            reason_codes: 0,
            model: None,
        }
    }
}

use crate::context::ContextFeatures;
