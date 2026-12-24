// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-layer`: the pure, tokio-free layer contract crate of ADR-0039.
//!
//! It fixes the contracts every channel and optional layer shares:
//!
//! * four typed envelopes — **Fact** (ADR-0024 unchanged), **Intent**, **Feedback** and
//!   **Output** — with schema/contract versioning, origin, provenance, fail-closed privacy
//!   markers and explicit bounds ([`envelope`]);
//! * layer descriptors, capabilities, budgets, the explicit state machine and deterministic
//!   registry/health views ([`layer`]);
//! * pipeline contracts: declared inputs/outputs, envelope grants, fault isolation,
//!   backpressure, cooperative cancellation, stale-reply tagging and the no-blocking rule
//!   ([`pipeline`]);
//! * L0–L7 DAG topology validation ([`dag`]);
//! * append-only plugin/extension navigation-augmentation fact groups ([`augmentation`]);
//! * text-free integer experience events and checkpoint metadata ([`experience`]);
//! * truth-separation invariant helpers extending ADR-0037 Proposition A ([`truth`]);
//! * pure schema-12 `[experimental]` flag/effective-rule types ([`config`]);
//! * bounds/limits ([`bounds`]) and typed fail-closed errors ([`error`]).
//!
//! Neutral: no tokio, no transport, no I/O, no connector or runtime type. `cargo xtask deps`
//! enforces the dependency allowlist; `cargo xtask strings`/`legacy` remain clean.

#![forbid(unsafe_code)]

pub mod augmentation;
pub mod bounds;
pub mod codes;
pub mod config;
pub mod dag;
pub mod envelope;
pub mod error;
pub mod experience;
pub mod layer;
pub mod pipeline;
pub mod privacy;
pub mod truth;
pub mod version;

pub use augmentation::{
    AUGMENTATION_SCHEMA_VERSION, AugmentationClass, AugmentationFact, AugmentationGroup,
    AugmentationValue, AugmentationValueKind, NavHintPayload, augmentation_group_by_code,
    check_append_only, validate_registry,
};
pub use codes::{ConfClass, SourceClass, TrustTier};
pub use config::{
    ConfigWarning, EffectiveFlags, ExperimentalFlags, ExperimentalKey, SCHEMA_VERSION,
};
pub use dag::{DagViolation, LayerDag, LayerEdge, allowed_dependency};
pub use envelope::{
    Basis, Envelope, EnvelopeFamily, FactBody, FactChange, FactEnvelope, FactValueWire,
    FeedbackEnvelope, IntentBody, IntentChannel, IntentEnvelope, Origin, OriginChannel, OutputBody,
    OutputEnvelope, Provenance, fact_group_code_known, is_evidence_code,
};
pub use error::LayerError;
pub use experience::{
    ChannelCode, CheckpointTable, ChecksumKind, DwellBucket, EXP_EVENT_SCHEMA, Endianness,
    ExpAggregateMeta, ExpCheckpointMeta, ExpEvent, ExpModelMeta, ModeCode, NodeClass, OutcomeCode,
    TrainerId, gate_experience_event, require_feedback_privacy,
};
pub use layer::{
    Capabilities, DegradeCode, LayerBudgets, LayerCounters, LayerDescriptor, LayerEvent,
    LayerHealth, LayerId, LayerKind, LayerLevel, LayerRegistry, LayerState, LayerStatus,
    capability,
};
pub use pipeline::{
    Backpressure, CancelToken, ContractSet, EnvelopeGrants, ExecutionPath, Fallback, FamilySet,
    FaultPolicy, LayerContract, LayerContractSpec, LayerIo, LayerOutcome, RequestTag,
    allowed_envelope_families, allowed_inputs, allowed_outputs, optional_layer_may_see,
    optional_privacy_gate,
};
pub use privacy::{
    EligibilityInput, HashedScopeKey, Marked, PrivacyClass, PrivacyExclusion, PrivacyMark,
    Redaction,
};
pub use truth::{
    AdvisoryOutput, ContentOutput, ExperienceOutput, MapOutput, OutputClass,
    TRUTH_SEPARATION_VERSION, TruthSurface, TruthViolation, WeightsOutput, check_advisory_origin,
    check_truth_separation, check_truth_write, may_write_truth,
};
pub use version::{
    CONTRACT_TABLE, CONTRACT_VERSION, ContractId, ContractVersion, ENRICH_TABLE_VERSION, EXP_V1,
    EXP_V2, FACT_V1, FIELD_V1, FROZEN_TABLE_VERSIONS, FUSION_TABLE_VERSION, GIST_TABLE_VERSION,
    GIST_V1, GRAPH_V1, HIERARCHY_TABLE_VERSION, HIERARCHY_V1, INTENT_V1, LAYER_V1,
    LEARNED_TABLE_VERSION, LEARNED_V1, LEARNED_V2, LEARNED_V2_TABLE_VERSION, MAP_V1, OUTPUT_V1,
    PRES_V1, RELATED_TABLE_VERSION, SIMILARITY_TABLE_VERSION, SIMILARITY_V3,
    SIMILARITY_V3_TABLE_VERSION, SIMILARITY_V4, SIMILARITY_V4_TABLE_VERSION, WEIGHTS_V1,
    WEIGHTS_V2, is_known_contract, known_versions,
};
