// SPDX-License-Identifier: GPL-3.0-or-later
//! Text-free integer feedback events and checkpoint metadata (ADR-0039 §4.1, §4.4).
//!
//! No raw text, name, URL, keystroke, speech content, raw timestamp or node identity exists in
//! these types: every field is an integer code, a coarse bucket, a boolean or a keyed-hash scope
//! tag. `Debug` does not dump fields (ADR-0039 §4.1: POD, no raw debug dumps). Deserialisation
//! validates every code range fail-closed.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bounds::{
    ALLOWED_GRU_HIDDEN, CHECKPOINT_MAGIC, DEFAULT_INFERRED_TTL_MS, EXP_EVENT_SCHEMA_VERSION,
    MAX_CHECKPOINT_BYTES, MAX_CHOOSER_RANK, MAX_DEPTH_CLASS, MAX_EXP_COMMANDS, MAX_EXP_VIEW_MASK,
    MAX_HEURISTIC_BYTES, MAX_HEURISTIC_CONTEXTS, MAX_ITEM_CLASS, MAX_MODEL_INPUT_DIM,
    MAX_MODEL_PARAMS, MAX_REPLAY_BYTES, MAX_TABLE_VERSIONS,
};
use crate::error::LayerError;
use crate::privacy::{HashedScopeKey, PrivacyMark};
use crate::version::{
    ContractVersion, ENRICH_TABLE_VERSION, EXP_V1, EXP_V2, FUSION_TABLE_VERSION,
    RELATED_TABLE_VERSION, SIMILARITY_TABLE_VERSION,
};

/// Re-export the default TTL for optional-layer callers.
pub const DEFAULT_EXPERIENCE_TTL_MS: u32 = DEFAULT_INFERRED_TTL_MS;
/// Schema version of the feedback event payload (`gorca.exp.v1`).
pub const EXP_EVENT_SCHEMA: u16 = EXP_EVENT_SCHEMA_VERSION;

/// Mode code of an experience event (append-only codes: Focus/Browse/Review/Chooser/Map/Prompt).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeCode {
    Focus,
    Browse,
    Review,
    Chooser,
    Map,
    Prompt,
}

impl ModeCode {
    /// Every mode in code order.
    pub const ALL: [ModeCode; 6] = [
        ModeCode::Focus,
        ModeCode::Browse,
        ModeCode::Review,
        ModeCode::Chooser,
        ModeCode::Map,
        ModeCode::Prompt,
    ];

    /// Wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            ModeCode::Focus => 0,
            ModeCode::Browse => 1,
            ModeCode::Review => 2,
            ModeCode::Chooser => 3,
            ModeCode::Map => 4,
            ModeCode::Prompt => 5,
        }
    }

    /// Decode a wire code; `None` for an unregistered code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(ModeCode::Focus),
            1 => Some(ModeCode::Browse),
            2 => Some(ModeCode::Review),
            3 => Some(ModeCode::Chooser),
            4 => Some(ModeCode::Map),
            5 => Some(ModeCode::Prompt),
            _ => None,
        }
    }
}

/// Channel code of an experience event (Key/BrailleKey/Pointer/Chooser/Command/Map).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelCode {
    Key,
    BrailleKey,
    Pointer,
    Chooser,
    Command,
    Map,
}

impl ChannelCode {
    pub const ALL: [ChannelCode; 6] = [
        ChannelCode::Key,
        ChannelCode::BrailleKey,
        ChannelCode::Pointer,
        ChannelCode::Chooser,
        ChannelCode::Command,
        ChannelCode::Map,
    ];

    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            ChannelCode::Key => 0,
            ChannelCode::BrailleKey => 1,
            ChannelCode::Pointer => 2,
            ChannelCode::Chooser => 3,
            ChannelCode::Command => 4,
            ChannelCode::Map => 5,
        }
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(ChannelCode::Key),
            1 => Some(ChannelCode::BrailleKey),
            2 => Some(ChannelCode::Pointer),
            3 => Some(ChannelCode::Chooser),
            4 => Some(ChannelCode::Command),
            5 => Some(ChannelCode::Map),
            _ => None,
        }
    }
}

/// Outcome code (Advanced/Repeated/Skipped/Activated/Back/Stayed/Cancelled).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeCode {
    Advanced,
    Repeated,
    Skipped,
    Activated,
    Back,
    Stayed,
    Cancelled,
}

impl OutcomeCode {
    pub const ALL: [OutcomeCode; 7] = [
        OutcomeCode::Advanced,
        OutcomeCode::Repeated,
        OutcomeCode::Skipped,
        OutcomeCode::Activated,
        OutcomeCode::Back,
        OutcomeCode::Stayed,
        OutcomeCode::Cancelled,
    ];

    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            OutcomeCode::Advanced => 0,
            OutcomeCode::Repeated => 1,
            OutcomeCode::Skipped => 2,
            OutcomeCode::Activated => 3,
            OutcomeCode::Back => 4,
            OutcomeCode::Stayed => 5,
            OutcomeCode::Cancelled => 6,
        }
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(OutcomeCode::Advanced),
            1 => Some(OutcomeCode::Repeated),
            2 => Some(OutcomeCode::Skipped),
            3 => Some(OutcomeCode::Activated),
            4 => Some(OutcomeCode::Back),
            5 => Some(OutcomeCode::Stayed),
            6 => Some(OutcomeCode::Cancelled),
            _ => None,
        }
    }
}

/// Coarse dwell bucket: 0 = < 250 ms, 1 = < 1 s, 2 = < 3 s, 3 = >= 3 s.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DwellBucket {
    Under250Ms,
    Under1S,
    Under3S,
    Over3S,
}

impl DwellBucket {
    pub const ALL: [DwellBucket; 4] = [
        DwellBucket::Under250Ms,
        DwellBucket::Under1S,
        DwellBucket::Under3S,
        DwellBucket::Over3S,
    ];

    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            DwellBucket::Under250Ms => 0,
            DwellBucket::Under1S => 1,
            DwellBucket::Under3S => 2,
            DwellBucket::Over3S => 3,
        }
    }

    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(DwellBucket::Under250Ms),
            1 => Some(DwellBucket::Under1S),
            2 => Some(DwellBucket::Under3S),
            3 => Some(DwellBucket::Over3S),
            _ => None,
        }
    }
}

/// Coarse node class of an experience event; no node id, text or name.
#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct NodeClass {
    pub role: u16,
    pub parent_role: u16,
    pub depth: u8,
    pub flags: u16,
    pub children: u8,
    pub has_text: bool,
    pub view_mask: u8,
    pub status: u8,
    pub landmark: u8,
}

impl fmt::Debug for NodeClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NodeClass(..)")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNodeClass {
    role: u16,
    parent_role: u16,
    depth: u8,
    flags: u16,
    children: u8,
    has_text: bool,
    view_mask: u8,
    status: u8,
    landmark: u8,
}

impl NodeClass {
    /// Validate the coarse feature bounds.
    ///
    /// # Errors
    /// Returns [`LayerError::Range`] for an out-of-range depth or view mask.
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.depth > MAX_DEPTH_CLASS {
            return Err(LayerError::OutOfBounds {
                field: "node.depth",
                value: u64::from(self.depth),
                max: u64::from(MAX_DEPTH_CLASS),
            });
        }
        if self.view_mask & !MAX_EXP_VIEW_MASK != 0 {
            return Err(LayerError::OutOfBounds {
                field: "node.view_mask",
                value: u64::from(self.view_mask),
                max: u64::from(MAX_EXP_VIEW_MASK),
            });
        }
        Ok(())
    }
}

impl TryFrom<RawNodeClass> for NodeClass {
    type Error = LayerError;

    fn try_from(raw: RawNodeClass) -> Result<Self, Self::Error> {
        let node = NodeClass {
            role: raw.role,
            parent_role: raw.parent_role,
            depth: raw.depth,
            flags: raw.flags,
            children: raw.children,
            has_text: raw.has_text,
            view_mask: raw.view_mask,
            status: raw.status,
            landmark: raw.landmark,
        };
        node.validate()?;
        Ok(node)
    }
}

impl<'de> Deserialize<'de> for NodeClass {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawNodeClass::deserialize(deserializer)?;
        NodeClass::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// One feedback signal (ADR-0039 §4.1). Fixed-size, integer codes only, never a fact, never
/// fused, never carried by a plugin/source transport.
#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct ExpEvent {
    pub seq: u64,
    pub day: u32,
    pub scope: HashedScopeKey,
    pub mode: u8,
    pub channel: u8,
    pub command: u16,
    pub prev_command: Option<u16>,
    pub node: NodeClass,
    pub outcome: u8,
    pub dwell: u8,
    pub chooser_rank: Option<u8>,
    pub item_class: u8,
}

impl fmt::Debug for ExpEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExpEvent(..)")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpEvent {
    seq: u64,
    day: u32,
    scope: HashedScopeKey,
    mode: u8,
    channel: u8,
    command: u16,
    prev_command: Option<u16>,
    node: NodeClass,
    outcome: u8,
    dwell: u8,
    chooser_rank: Option<u8>,
    item_class: u8,
}

impl ExpEvent {
    /// Validate every code range and bound (fail-closed).
    ///
    /// # Errors
    /// Returns [`LayerError::ExpEventRejected`] or [`LayerError::OutOfBounds`].
    pub fn validate(&self) -> Result<(), LayerError> {
        if ModeCode::from_code(self.mode).is_none() {
            return Err(LayerError::ExpEventRejected("unknown mode code"));
        }
        if ChannelCode::from_code(self.channel).is_none() {
            return Err(LayerError::ExpEventRejected("unknown channel code"));
        }
        if OutcomeCode::from_code(self.outcome).is_none() {
            return Err(LayerError::ExpEventRejected("unknown outcome code"));
        }
        if DwellBucket::from_code(self.dwell).is_none() {
            return Err(LayerError::ExpEventRejected("unknown dwell bucket"));
        }
        if let Some(rank) = self.chooser_rank
            && rank > MAX_CHOOSER_RANK
        {
            return Err(LayerError::OutOfBounds {
                field: "chooser_rank",
                value: u64::from(rank),
                max: u64::from(MAX_CHOOSER_RANK),
            });
        }
        if self.item_class > MAX_ITEM_CLASS {
            return Err(LayerError::OutOfBounds {
                field: "item_class",
                value: u64::from(self.item_class),
                max: u64::from(MAX_ITEM_CLASS),
            });
        }
        self.node.validate()?;
        Ok(())
    }
}

impl TryFrom<RawExpEvent> for ExpEvent {
    type Error = LayerError;

    fn try_from(raw: RawExpEvent) -> Result<Self, Self::Error> {
        let event = ExpEvent {
            seq: raw.seq,
            day: raw.day,
            scope: raw.scope,
            mode: raw.mode,
            channel: raw.channel,
            command: raw.command,
            prev_command: raw.prev_command,
            node: raw.node,
            outcome: raw.outcome,
            dwell: raw.dwell,
            chooser_rank: raw.chooser_rank,
            item_class: raw.item_class,
        };
        event.validate()?;
        Ok(event)
    }
}

impl<'de> Deserialize<'de> for ExpEvent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawExpEvent::deserialize(deserializer)?;
        ExpEvent::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// Aggregate table metadata (ADR-0039 §4.2): counts only, never an event trace.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExpAggregateMeta {
    pub scope: HashedScopeKey,
    pub total_events: u64,
    pub dropped_events: u64,
    pub contexts: u16,
    pub contexts_cap: u16,
    pub commands: u16,
    pub transitions: u32,
    pub bytes_estimate: u32,
    pub last_day: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpAggregateMeta {
    scope: HashedScopeKey,
    total_events: u64,
    dropped_events: u64,
    contexts: u16,
    contexts_cap: u16,
    commands: u16,
    transitions: u32,
    bytes_estimate: u32,
    last_day: u32,
}

impl ExpAggregateMeta {
    /// Validate the bounded aggregate table metadata.
    ///
    /// # Errors
    /// Returns [`LayerError::CheckpointInvalid`] or [`LayerError::OutOfBounds`].
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.contexts_cap == 0 || self.contexts_cap > MAX_HEURISTIC_CONTEXTS {
            return Err(LayerError::CheckpointInvalid(
                "contexts_cap outside 1..=MAX_HEURISTIC_CONTEXTS",
            ));
        }
        if self.contexts > self.contexts_cap {
            return Err(LayerError::CheckpointInvalid(
                "context count exceeds table cap",
            ));
        }
        if self.commands > MAX_EXP_COMMANDS {
            return Err(LayerError::OutOfBounds {
                field: "aggregate.commands",
                value: u64::from(self.commands),
                max: u64::from(MAX_EXP_COMMANDS),
            });
        }
        if self.bytes_estimate > MAX_HEURISTIC_BYTES {
            return Err(LayerError::OutOfBounds {
                field: "aggregate.bytes_estimate",
                value: u64::from(self.bytes_estimate),
                max: u64::from(MAX_HEURISTIC_BYTES),
            });
        }
        Ok(())
    }
}

impl TryFrom<RawExpAggregateMeta> for ExpAggregateMeta {
    type Error = LayerError;

    fn try_from(raw: RawExpAggregateMeta) -> Result<Self, Self::Error> {
        let meta = ExpAggregateMeta {
            scope: raw.scope,
            total_events: raw.total_events,
            dropped_events: raw.dropped_events,
            contexts: raw.contexts,
            contexts_cap: raw.contexts_cap,
            commands: raw.commands,
            transitions: raw.transitions,
            bytes_estimate: raw.bytes_estimate,
            last_day: raw.last_day,
        };
        meta.validate()?;
        Ok(meta)
    }
}

impl<'de> Deserialize<'de> for ExpAggregateMeta {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawExpAggregateMeta::deserialize(deserializer)?;
        ExpAggregateMeta::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// Model configuration recorded in a `gorca.exp.v2` checkpoint (no weights here).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrainerId {
    HeuristicsV1,
    GruV1,
}

/// Model hyperparameters and size accounting of a checkpoint.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExpModelMeta {
    pub hidden_size: u16,
    pub input_dim: u16,
    pub vocab_size: u16,
    pub param_count: u32,
    pub adam_moment_count: u32,
    pub adam_step: u32,
    pub replay_bytes: u32,
    pub trainer: TrainerId,
    pub validation_guard_checks: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpModelMeta {
    hidden_size: u16,
    input_dim: u16,
    vocab_size: u16,
    param_count: u32,
    adam_moment_count: u32,
    adam_step: u32,
    replay_bytes: u32,
    trainer: TrainerId,
    validation_guard_checks: u8,
}

impl ExpModelMeta {
    /// Validate the model section bounds (ADR-0039 §4.3).
    ///
    /// # Errors
    /// Returns [`LayerError::CheckpointInvalid`] / [`LayerError::OutOfBounds`].
    pub fn validate(&self) -> Result<(), LayerError> {
        if !ALLOWED_GRU_HIDDEN.contains(&self.hidden_size) {
            return Err(LayerError::CheckpointInvalid(
                "hidden size must be 32 or 64",
            ));
        }
        if self.input_dim == 0 || self.input_dim > MAX_MODEL_INPUT_DIM {
            return Err(LayerError::OutOfBounds {
                field: "model.input_dim",
                value: u64::from(self.input_dim),
                max: u64::from(MAX_MODEL_INPUT_DIM),
            });
        }
        if self.vocab_size == 0 {
            return Err(LayerError::CheckpointInvalid("vocab size must be non-zero"));
        }
        if self.param_count == 0 || self.param_count > MAX_MODEL_PARAMS {
            return Err(LayerError::OutOfBounds {
                field: "model.param_count",
                value: u64::from(self.param_count),
                max: u64::from(MAX_MODEL_PARAMS),
            });
        }
        let moment_cap = u64::from(self.param_count) * 3;
        if u64::from(self.adam_moment_count) > moment_cap {
            return Err(LayerError::CheckpointInvalid(
                "Adam moments exceed 3x parameter count",
            ));
        }
        if u64::from(self.replay_bytes) > MAX_REPLAY_BYTES {
            return Err(LayerError::OutOfBounds {
                field: "model.replay_bytes",
                value: u64::from(self.replay_bytes),
                max: MAX_REPLAY_BYTES,
            });
        }
        if self.validation_guard_checks == 0 {
            return Err(LayerError::CheckpointInvalid(
                "validation guard checks must be non-zero",
            ));
        }
        Ok(())
    }
}

impl TryFrom<RawExpModelMeta> for ExpModelMeta {
    type Error = LayerError;

    fn try_from(raw: RawExpModelMeta) -> Result<Self, Self::Error> {
        let meta = ExpModelMeta {
            hidden_size: raw.hidden_size,
            input_dim: raw.input_dim,
            vocab_size: raw.vocab_size,
            param_count: raw.param_count,
            adam_moment_count: raw.adam_moment_count,
            adam_step: raw.adam_step,
            replay_bytes: raw.replay_bytes,
            trainer: raw.trainer,
            validation_guard_checks: raw.validation_guard_checks,
        };
        meta.validate()?;
        Ok(meta)
    }
}

impl<'de> Deserialize<'de> for ExpModelMeta {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawExpModelMeta::deserialize(deserializer)?;
        ExpModelMeta::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// Byte order fixed to little-endian in `gorca.exp.v1`/`v2`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Endianness {
    Little,
}

/// Trailing integrity check required by the checkpoint format.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksumKind {
    Sha256,
}

/// Closed, append-only table version ids recorded in a checkpoint header.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum CheckpointTable {
    #[serde(rename = "exp.heur.v1")]
    ExpHeurV1,
    #[serde(rename = "fusion.v1")]
    FusionV1,
    #[serde(rename = "similarity.v2")]
    SimilarityV2,
    #[serde(rename = "enrich.v1")]
    EnrichV1,
    #[serde(rename = "related.v2")]
    RelatedV2,
    #[serde(rename = "exp.gru.v1")]
    ExpGruV1,
    #[serde(rename = "exp.map.v1")]
    ExpMapV1,
}

impl CheckpointTable {
    /// Stable version string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CheckpointTable::ExpHeurV1 => "exp.heur.v1",
            CheckpointTable::FusionV1 => FUSION_TABLE_VERSION,
            CheckpointTable::SimilarityV2 => SIMILARITY_TABLE_VERSION,
            CheckpointTable::EnrichV1 => ENRICH_TABLE_VERSION,
            CheckpointTable::RelatedV2 => RELATED_TABLE_VERSION,
            CheckpointTable::ExpGruV1 => "exp.gru.v1",
            CheckpointTable::ExpMapV1 => "exp.map.v1",
        }
    }
}

/// Checkpoint header flags (append-only bit set).
pub const EXP_FLAG_HEURISTICS: u32 = 1 << 0;
pub const EXP_FLAG_MODEL: u32 = 1 << 1;
pub const EXP_FLAG_EXPERIENCE_MAP: u32 = 1 << 2;
/// All currently defined checkpoint flags.
pub const EXP_FLAG_MASK: u32 = EXP_FLAG_HEURISTICS | EXP_FLAG_MODEL | EXP_FLAG_EXPERIENCE_MAP;

/// Format version of `gorca.exp.v1` (heuristics only).
pub const EXP_FORMAT_V1: u16 = 1;
/// Format version of `gorca.exp.v2` (aggregates + model).
pub const EXP_FORMAT_V2: u16 = 2;

/// Metadata of one `gorca.exp.v1`/`v2` checkpoint header (no weights, no event trace, no text).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExpCheckpointMeta {
    pub magic: [u8; 4],
    pub format_version: u16,
    pub contract: ContractVersion,
    pub endianness: Endianness,
    pub scope: HashedScopeKey,
    pub feature_schema: u16,
    pub table_versions: Vec<CheckpointTable>,
    pub created_day: u32,
    pub updated_day: u32,
    pub aggregate: ExpAggregateMeta,
    pub model: Option<ExpModelMeta>,
    pub trainer: TrainerId,
    pub flags: u32,
    pub total_bytes: u32,
    pub checksum: ChecksumKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpCheckpointMeta {
    magic: [u8; 4],
    format_version: u16,
    contract: ContractVersion,
    endianness: Endianness,
    scope: HashedScopeKey,
    feature_schema: u16,
    table_versions: Vec<CheckpointTable>,
    created_day: u32,
    updated_day: u32,
    aggregate: ExpAggregateMeta,
    model: Option<ExpModelMeta>,
    trainer: TrainerId,
    flags: u32,
    total_bytes: u32,
    checksum: ChecksumKind,
}

impl ExpCheckpointMeta {
    /// Validate magic, format/contract pair, table references, bounds and model/aggregate
    /// metadata (ADR-0039 LC-8).
    ///
    /// # Errors
    /// Returns a typed error on any mismatch; loading falls back closed on failure.
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.magic != CHECKPOINT_MAGIC {
            return Err(LayerError::InvalidMagic);
        }
        self.contract.validate()?;
        match (self.format_version, &self.contract) {
            (EXP_FORMAT_V1, c) if c == &EXP_V1 => {
                if self.model.is_some() {
                    return Err(LayerError::CheckpointInvalid("v1 must not contain a model"));
                }
                if self.trainer != TrainerId::HeuristicsV1 {
                    return Err(LayerError::CheckpointInvalid(
                        "v1 trainer must be heuristics",
                    ));
                }
            }
            (EXP_FORMAT_V2, c) if c == &EXP_V2 => {
                if self.model.is_none() {
                    return Err(LayerError::CheckpointInvalid("v2 requires a model section"));
                }
                if self.trainer != TrainerId::GruV1 {
                    return Err(LayerError::CheckpointInvalid("v2 trainer must be model"));
                }
            }
            _ => {
                return Err(LayerError::CheckpointInvalid(
                    "format version and contract version disagree",
                ));
            }
        }
        if self.feature_schema != EXP_EVENT_SCHEMA_VERSION {
            return Err(LayerError::UnsupportedVersion {
                found: u64::from(self.feature_schema),
                expected: u64::from(EXP_EVENT_SCHEMA_VERSION),
            });
        }
        if self.created_day > self.updated_day {
            return Err(LayerError::CheckpointInvalid(
                "created day after updated day",
            ));
        }
        if self.table_versions.is_empty() || self.table_versions.len() > MAX_TABLE_VERSIONS {
            return Err(LayerError::CheckpointInvalid(
                "table version list length out of bounds",
            ));
        }
        for pair in self.table_versions.windows(2) {
            match pair {
                [a, b] if a < b => {}
                _ => {
                    return Err(LayerError::CheckpointInvalid(
                        "table versions must be sorted and unique",
                    ));
                }
            }
        }
        if !self.table_versions.contains(&CheckpointTable::ExpHeurV1) {
            return Err(LayerError::CheckpointInvalid(
                "checkpoint must reference exp.heur.v1",
            ));
        }
        if self.flags & !EXP_FLAG_MASK != 0 {
            return Err(LayerError::OutOfBounds {
                field: "checkpoint.flags",
                value: u64::from(self.flags),
                max: u64::from(EXP_FLAG_MASK),
            });
        }
        if self.total_bytes == 0 || u64::from(self.total_bytes) > MAX_CHECKPOINT_BYTES {
            return Err(LayerError::OutOfBounds {
                field: "checkpoint.total_bytes",
                value: u64::from(self.total_bytes),
                max: MAX_CHECKPOINT_BYTES,
            });
        }
        self.aggregate.validate()?;
        if let Some(model) = &self.model {
            model.validate()?;
        }
        if self.aggregate.scope != self.scope {
            return Err(LayerError::CheckpointInvalid(
                "aggregate scope disagrees with header scope",
            ));
        }
        Ok(())
    }
}

impl TryFrom<RawExpCheckpointMeta> for ExpCheckpointMeta {
    type Error = LayerError;

    fn try_from(raw: RawExpCheckpointMeta) -> Result<Self, Self::Error> {
        let meta = ExpCheckpointMeta {
            magic: raw.magic,
            format_version: raw.format_version,
            contract: raw.contract,
            endianness: raw.endianness,
            scope: raw.scope,
            feature_schema: raw.feature_schema,
            table_versions: raw.table_versions,
            created_day: raw.created_day,
            updated_day: raw.updated_day,
            aggregate: raw.aggregate,
            model: raw.model,
            trainer: raw.trainer,
            flags: raw.flags,
            total_bytes: raw.total_bytes,
            checksum: raw.checksum,
        };
        meta.validate()?;
        Ok(meta)
    }
}

impl<'de> Deserialize<'de> for ExpCheckpointMeta {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawExpCheckpointMeta::deserialize(deserializer)?;
        ExpCheckpointMeta::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// Admit an event through the privacy gate before it becomes a feedback signal.
///
/// # Errors
/// Returns [`LayerError::PrivacyExcluded`] when the marker or input is not eligible.
pub fn gate_experience_event(
    privacy: &crate::privacy::EligibilityInput,
    _event: &ExpEvent,
) -> Result<(), LayerError> {
    privacy.check().map_err(LayerError::PrivacyExcluded)
}

/// A feedback envelope's privacy marker must be `Normal`; anything else fails closed rather
/// than being silently dropped.
///
/// # Errors
/// Returns [`LayerError::PrivacyNotEligible`] for a non-`Normal` marker.
pub fn require_feedback_privacy(mark: PrivacyMark) -> Result<(), LayerError> {
    if mark == PrivacyMark::Normal {
        Ok(())
    } else {
        Err(LayerError::PrivacyNotEligible(mark))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounds::MAX_CHECKPOINT_BYTES;

    fn node() -> NodeClass {
        NodeClass {
            role: 28,
            parent_role: 20,
            depth: 3,
            flags: 0b101,
            children: 2,
            has_text: true,
            view_mask: 0b11111,
            status: 0,
            landmark: 1,
        }
    }

    fn event() -> ExpEvent {
        ExpEvent {
            seq: 42,
            day: 19_700,
            scope: HashedScopeKey::from_hmac_tag(0xdead_beef_1234_5678),
            mode: ModeCode::Browse.code(),
            channel: ChannelCode::Key.code(),
            command: 7,
            prev_command: Some(3),
            node: node(),
            outcome: OutcomeCode::Advanced.code(),
            dwell: DwellBucket::Under1S.code(),
            chooser_rank: Some(MAX_CHOOSER_RANK),
            item_class: 2,
        }
    }

    fn aggregate() -> ExpAggregateMeta {
        ExpAggregateMeta {
            scope: HashedScopeKey::from_hmac_tag(0xdead_beef_1234_5678),
            total_events: 100,
            dropped_events: 5,
            contexts: 12,
            contexts_cap: MAX_HEURISTIC_CONTEXTS,
            commands: 10,
            transitions: 40,
            bytes_estimate: 4096,
            last_day: 19_700,
        }
    }

    fn model() -> ExpModelMeta {
        ExpModelMeta {
            hidden_size: 32,
            input_dim: 48,
            vocab_size: 48,
            param_count: 12_000,
            adam_moment_count: 24_000,
            adam_step: 0,
            replay_bytes: u32::try_from(MAX_REPLAY_BYTES).unwrap(),
            trainer: TrainerId::GruV1,
            validation_guard_checks: 3,
        }
    }

    fn meta_v1() -> ExpCheckpointMeta {
        ExpCheckpointMeta {
            magic: CHECKPOINT_MAGIC,
            format_version: EXP_FORMAT_V1,
            contract: EXP_V1,
            endianness: Endianness::Little,
            scope: HashedScopeKey::from_hmac_tag(0xdead_beef_1234_5678),
            feature_schema: EXP_EVENT_SCHEMA,
            table_versions: vec![CheckpointTable::ExpHeurV1, CheckpointTable::FusionV1],
            created_day: 19_690,
            updated_day: 19_700,
            aggregate: aggregate(),
            model: None,
            trainer: TrainerId::HeuristicsV1,
            flags: EXP_FLAG_HEURISTICS,
            total_bytes: 12_345,
            checksum: ChecksumKind::Sha256,
        }
    }

    fn meta_v2() -> ExpCheckpointMeta {
        ExpCheckpointMeta {
            magic: CHECKPOINT_MAGIC,
            format_version: EXP_FORMAT_V2,
            contract: EXP_V2,
            endianness: Endianness::Little,
            scope: HashedScopeKey::from_hmac_tag(0xdead_beef_1234_5678),
            feature_schema: EXP_EVENT_SCHEMA,
            table_versions: vec![CheckpointTable::ExpHeurV1, CheckpointTable::FusionV1],
            created_day: 19_690,
            updated_day: 19_700,
            aggregate: aggregate(),
            model: Some(model()),
            trainer: TrainerId::GruV1,
            flags: EXP_FLAG_HEURISTICS | EXP_FLAG_MODEL,
            total_bytes: 60_000,
            checksum: ChecksumKind::Sha256,
        }
    }

    #[test]
    fn event_json_roundtrip() {
        let ev = event();
        ev.validate().unwrap();
        let json = serde_json::to_string(&ev).unwrap();
        let back: ExpEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ev);
    }

    #[test]
    fn event_json_has_no_string_values_and_no_unknown_fields() {
        fn check(v: &serde_json::Value) {
            match v {
                serde_json::Value::String(s) => panic!("unexpected string value {s:?}"),
                serde_json::Value::Array(items) => items.iter().for_each(check),
                serde_json::Value::Object(map) => map.values().for_each(check),
                _ => {}
            }
        }
        let json = serde_json::to_string(&event()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        check(&value);
        let mut obj: serde_json::Map<String, serde_json::Value> =
            value.as_object().unwrap().clone();
        obj.insert("unknown".to_owned(), serde_json::Value::Bool(true));
        let bad = serde_json::Value::Object(obj).to_string();
        assert!(serde_json::from_str::<ExpEvent>(&bad).is_err());
        let mut nested: serde_json::Value = serde_json::from_str(&json).unwrap();
        nested
            .get_mut("node")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("name".to_owned(), serde_json::Value::String("x".to_owned()));
        assert!(serde_json::from_str::<ExpEvent>(&nested.to_string()).is_err());
    }

    #[test]
    fn event_rejects_out_of_range_codes_and_bounds() {
        let cases: [fn(&mut ExpEvent); 8] = [
            |e| e.mode = 6,
            |e| e.channel = 6,
            |e| e.outcome = 7,
            |e| e.dwell = 4,
            |e| e.chooser_rank = Some(9),
            |e| e.item_class = 16,
            |e| e.node.depth = 32,
            |e| e.node.view_mask = 0x20,
        ];
        for mutate in cases {
            let mut ev = event();
            mutate(&mut ev);
            assert!(ev.validate().is_err(), "{ev:?}");
            let json = serde_json::to_string(&ev).unwrap();
            assert!(serde_json::from_str::<ExpEvent>(&json).is_err());
        }
        // Boundary values pass.
        let mut ev = event();
        ev.mode = ModeCode::Prompt.code();
        ev.channel = ChannelCode::Map.code();
        ev.outcome = OutcomeCode::Cancelled.code();
        ev.dwell = DwellBucket::Over3S.code();
        ev.chooser_rank = None;
        ev.item_class = MAX_ITEM_CLASS;
        ev.node.depth = MAX_DEPTH_CLASS;
        ev.validate().unwrap();
    }

    #[test]
    fn debug_does_not_dump_event_fields() {
        let dumped = format!("{:?}", event());
        assert_eq!(dumped, "ExpEvent(..)");
        let node_dumped = format!("{:?}", node());
        assert_eq!(node_dumped, "NodeClass(..)");
    }

    #[test]
    fn feedback_privacy_gate_is_fail_closed() {
        let ev = event();
        assert!(gate_experience_event(&crate::privacy::EligibilityInput::eligible(), &ev).is_ok());
        let mut excluded = crate::privacy::EligibilityInput::eligible();
        excluded.password = true;
        assert!(matches!(
            gate_experience_event(&excluded, &ev),
            Err(LayerError::PrivacyExcluded(
                crate::privacy::PrivacyExclusion::Password
            ))
        ));
        assert!(require_feedback_privacy(PrivacyMark::Normal).is_ok());
        for mark in PrivacyMark::ALL {
            if mark != PrivacyMark::Normal {
                assert!(matches!(
                    require_feedback_privacy(mark),
                    Err(LayerError::PrivacyNotEligible(_))
                ));
            }
        }
    }

    #[test]
    fn aggregate_and_model_metadata_validate() {
        aggregate().validate().unwrap();
        model().validate().unwrap();
        let mut bad = aggregate();
        bad.contexts = bad.contexts_cap + 1;
        assert!(bad.validate().is_err());
        let mut bad = aggregate();
        bad.contexts_cap = 0;
        assert!(bad.validate().is_err());
        let mut bad = model();
        bad.hidden_size = 16;
        assert!(bad.validate().is_err());
        let mut bad = model();
        bad.adam_moment_count = bad.param_count * 4;
        assert!(bad.validate().is_err());
        let mut bad = model();
        bad.replay_bytes = u32::try_from(MAX_REPLAY_BYTES).unwrap() + 1;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn checkpoint_meta_roundtrip_v1_and_v2() {
        for meta in [meta_v1(), meta_v2()] {
            meta.validate().unwrap();
            let json = serde_json::to_string(&meta).unwrap();
            let back: ExpCheckpointMeta = serde_json::from_str(&json).unwrap();
            assert_eq!(back, meta);
        }
    }

    #[test]
    fn checkpoint_meta_rejects_mismatched_format_contract_magic_and_limits() {
        let mut bad = meta_v1();
        bad.magic = *b"XXXX";
        assert!(matches!(bad.validate(), Err(LayerError::InvalidMagic)));
        assert!(
            serde_json::from_str::<ExpCheckpointMeta>(&serde_json::to_string(&bad).unwrap())
                .is_err()
        );

        let mut bad = meta_v1();
        bad.contract = EXP_V2;
        assert!(
            serde_json::from_str::<ExpCheckpointMeta>(&serde_json::to_string(&bad).unwrap())
                .is_err()
        );

        let mut bad = meta_v1();
        bad.model = Some(model());
        assert!(
            serde_json::from_str::<ExpCheckpointMeta>(&serde_json::to_string(&bad).unwrap())
                .is_err()
        );

        let mut bad = meta_v2();
        bad.model = None;
        assert!(
            serde_json::from_str::<ExpCheckpointMeta>(&serde_json::to_string(&bad).unwrap())
                .is_err()
        );

        let mut bad = meta_v1();
        bad.feature_schema = 2;
        assert!(matches!(
            bad.validate(),
            Err(LayerError::UnsupportedVersion {
                found: 2,
                expected: 1
            })
        ));

        let mut bad = meta_v1();
        bad.created_day = bad.updated_day + 1;
        assert!(bad.validate().is_err());

        let mut bad = meta_v1();
        bad.table_versions = vec![CheckpointTable::FusionV1, CheckpointTable::ExpHeurV1];
        assert!(bad.validate().is_err());

        let mut bad = meta_v1();
        bad.total_bytes = u32::try_from(MAX_CHECKPOINT_BYTES + 1).unwrap();
        assert!(bad.validate().is_err());

        let mut bad = meta_v1();
        bad.flags = 1 << 20;
        assert!(bad.validate().is_err());

        let mut bad = meta_v1();
        bad.aggregate.scope = HashedScopeKey::from_hmac_tag(1);
        assert!(bad.validate().is_err());

        let json = serde_json::to_string(&meta_v1()).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().insert(
            "raw_text".to_owned(),
            serde_json::Value::String("x".to_owned()),
        );
        assert!(serde_json::from_str::<ExpCheckpointMeta>(&value.to_string()).is_err());
    }

    #[test]
    fn checkpoint_table_names_are_frozen() {
        assert_eq!(CheckpointTable::ExpHeurV1.as_str(), "exp.heur.v1");
        assert_eq!(CheckpointTable::FusionV1.as_str(), "fusion.v1");
        assert_eq!(CheckpointTable::SimilarityV2.as_str(), "similarity.v2");
        assert_eq!(CheckpointTable::EnrichV1.as_str(), "enrich.v1");
        assert_eq!(CheckpointTable::RelatedV2.as_str(), "related.v2");
    }
}
