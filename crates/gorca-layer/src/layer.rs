// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer descriptors, contracts, state machine, registry and health view (ADR-0039 §3.1,
//! §3.3, §3.4).
//!
//! Every optional layer is described by a [`LayerDescriptor`] and moves through the explicit
//! [`LayerState`] machine: off means nothing starts, a failure degrades to the last ready
//! generation or the baseline fallback, and safe mode/config off returns to `Disabled`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bounds::{
    MAX_CONTRACTS_PER_LAYER, MAX_DEADLINE_MS, MAX_LAYER_BYTES, MAX_LAYER_ID_LEN, MAX_PREDICT_US,
    MAX_QUEUE_DEPTH,
};
use crate::error::LayerError;
use crate::privacy::PrivacyClass;
use crate::version::ContractVersion;

/// Layer ids are lowercase dotted or dashed identifiers such as `"experience.heuristics"`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct LayerId(Cow<'static, str>);

impl LayerId {
    fn check(id: &str) -> Result<(), LayerError> {
        if id.is_empty() || id.len() > MAX_LAYER_ID_LEN {
            return Err(LayerError::Malformed {
                field: "layer.id",
                detail: "length outside 1..=MAX_LAYER_ID_LEN",
            });
        }
        let mut chars = id.chars();
        let first = chars.next().unwrap_or(' ');
        if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
            return Err(LayerError::Malformed {
                field: "layer.id",
                detail: "must start with a lowercase letter or digit",
            });
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        {
            return Err(LayerError::Malformed {
                field: "layer.id",
                detail: "invalid character",
            });
        }
        Ok(())
    }

    /// Validate and build a static layer id.
    ///
    /// # Errors
    /// Returns [`LayerError::Malformed`] when the id is empty, too long or has invalid chars.
    pub fn new(id: &'static str) -> Result<Self, LayerError> {
        Self::check(id)?;
        Ok(Self(Cow::Borrowed(id)))
    }

    /// Validate and build an owned layer id (used by deserialisation).
    ///
    /// # Errors
    /// Returns [`LayerError::Malformed`] when the id is invalid.
    pub fn owned(id: String) -> Result<Self, LayerError> {
        Self::check(&id)?;
        Ok(Self(Cow::Owned(id)))
    }

    /// The id string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }
}

impl fmt::Display for LayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for LayerId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for LayerId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        LayerId::owned(s).map_err(serde::de::Error::custom)
    }
}

/// Nominal layer level of the ADR-0039 DAG (L5b is the map surface between L5 and L6).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub enum LayerLevel {
    #[serde(rename = "L0")]
    L0,
    #[serde(rename = "L1")]
    L1,
    #[serde(rename = "L2")]
    L2,
    #[serde(rename = "L3")]
    L3,
    #[serde(rename = "L4")]
    L4,
    #[serde(rename = "L5")]
    L5,
    #[serde(rename = "L5b")]
    L5b,
    #[serde(rename = "L6")]
    L6,
    #[serde(rename = "L7")]
    L7,
}

impl LayerLevel {
    /// Every level in DAG order.
    pub const ALL: [LayerLevel; 9] = [
        LayerLevel::L0,
        LayerLevel::L1,
        LayerLevel::L2,
        LayerLevel::L3,
        LayerLevel::L4,
        LayerLevel::L5,
        LayerLevel::L5b,
        LayerLevel::L6,
        LayerLevel::L7,
    ];

    /// Stable diagnostic name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            LayerLevel::L0 => "L0",
            LayerLevel::L1 => "L1",
            LayerLevel::L2 => "L2",
            LayerLevel::L3 => "L3",
            LayerLevel::L4 => "L4",
            LayerLevel::L5 => "L5",
            LayerLevel::L5b => "L5b",
            LayerLevel::L6 => "L6",
            LayerLevel::L7 => "L7",
        }
    }

    /// DAG rank; every allowed producer rank is strictly below the consumer rank.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            LayerLevel::L0 => 0,
            LayerLevel::L1 => 1,
            LayerLevel::L2 => 2,
            LayerLevel::L3 => 3,
            LayerLevel::L4 => 4,
            LayerLevel::L5 => 5,
            LayerLevel::L5b => 6,
            LayerLevel::L6 => 7,
            LayerLevel::L7 => 8,
        }
    }
}

/// Layer kind family of the L0–L7 DAG (ADR-0039 §3.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerKind {
    Source,
    Ingestion,
    Snapshot,
    Content,
    Field,
    Experience,
    Map,
    Presentation,
    Output,
}

impl LayerKind {
    /// Every layer kind in DAG order.
    pub const ALL: [LayerKind; 9] = [
        LayerKind::Source,
        LayerKind::Ingestion,
        LayerKind::Snapshot,
        LayerKind::Content,
        LayerKind::Field,
        LayerKind::Experience,
        LayerKind::Map,
        LayerKind::Presentation,
        LayerKind::Output,
    ];

    /// Nominal level.
    #[must_use]
    pub const fn level(self) -> LayerLevel {
        match self {
            LayerKind::Source => LayerLevel::L0,
            LayerKind::Ingestion => LayerLevel::L1,
            LayerKind::Snapshot => LayerLevel::L2,
            LayerKind::Content => LayerLevel::L3,
            LayerKind::Field => LayerLevel::L4,
            LayerKind::Experience => LayerLevel::L5,
            LayerKind::Map => LayerLevel::L5b,
            LayerKind::Presentation => LayerLevel::L6,
            LayerKind::Output => LayerLevel::L7,
        }
    }

    /// DAG rank.
    #[must_use]
    pub const fn rank(self) -> u8 {
        self.level().rank()
    }

    /// Stable diagnostic name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            LayerKind::Source => "source",
            LayerKind::Ingestion => "ingestion",
            LayerKind::Snapshot => "snapshot",
            LayerKind::Content => "content",
            LayerKind::Field => "field",
            LayerKind::Experience => "experience",
            LayerKind::Map => "map",
            LayerKind::Presentation => "presentation",
            LayerKind::Output => "output",
        }
    }

    /// Optional advisory layers that never run on the key→speech path (LC-4) and never own
    /// truth surfaces (LC-2).
    #[must_use]
    pub const fn is_optional_advisory(self) -> bool {
        match self {
            LayerKind::Content | LayerKind::Experience | LayerKind::Map => true,
            LayerKind::Source
            | LayerKind::Ingestion
            | LayerKind::Snapshot
            | LayerKind::Field
            | LayerKind::Presentation
            | LayerKind::Output => false,
        }
    }
}

/// Capability bits of a layer descriptor. Unknown bits fail validation.
pub mod capability {
    /// Explicit query command.
    pub const QUERY: u32 = 1 << 0;
    /// Build a snapshot/layout.
    pub const BUILD: u32 = 1 << 1;
    /// Incremental update.
    pub const UPDATE: u32 = 1 << 2;
    /// Explain record.
    pub const EXPLAIN: u32 = 1 << 3;
    /// Reset/purge.
    pub const RESET: u32 = 1 << 4;
    /// Persist a checkpoint.
    pub const PERSIST: u32 = 1 << 5;
    /// Learned weights/model.
    pub const LEARNED: u32 = 1 << 6;
    /// Map surface.
    pub const MAP: u32 = 1 << 7;
    /// All defined bits.
    pub const MASK: u32 = QUERY | BUILD | UPDATE | EXPLAIN | RESET | PERSIST | LEARNED | MAP;
}

/// Validated capability bits.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Capabilities(pub u32);

impl Capabilities {
    pub const EMPTY: Capabilities = Capabilities(0);
    pub const ALL: Capabilities = Capabilities(capability::MASK);

    /// True when every bit in `bits` is set.
    #[must_use]
    pub const fn contains(self, bits: u32) -> bool {
        self.0 & bits == bits
    }

    /// Raw bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Add bits.
    #[must_use]
    pub const fn with(self, bits: u32) -> Self {
        Self(self.0 | bits)
    }

    /// Validate that no capability bit is unknown.
    ///
    /// # Errors
    /// Returns [`LayerError::InvalidCapabilities`] for bits outside [`capability::MASK`].
    pub fn validate(self) -> Result<(), LayerError> {
        if self.0 & !capability::MASK != 0 {
            Err(LayerError::InvalidCapabilities(self.0))
        } else {
            Ok(())
        }
    }
}

/// Deadlines, bounded queue depth and byte budget of a layer worker (ADR-0039 §3.4).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerBudgets {
    pub query_ms: Option<u32>,
    pub build_ms: Option<u32>,
    pub update_ms: Option<u32>,
    pub predict_us: Option<u32>,
    pub debounce_ms: Option<u32>,
    pub train_slice_ms: Option<u32>,
    pub queue_depth: u16,
    pub max_bytes: u64,
}

impl LayerBudgets {
    /// Validate every present deadline and bound.
    ///
    /// # Errors
    /// Returns [`LayerError::Range`] / [`LayerError::OutOfBounds`].
    pub fn validate(&self) -> Result<(), LayerError> {
        for (field, value) in [
            ("budgets.query_ms", self.query_ms),
            ("budgets.build_ms", self.build_ms),
            ("budgets.update_ms", self.update_ms),
            ("budgets.debounce_ms", self.debounce_ms),
            ("budgets.train_slice_ms", self.train_slice_ms),
        ] {
            if let Some(ms) = value
                && (ms == 0 || ms > MAX_DEADLINE_MS)
            {
                return Err(LayerError::Range {
                    field,
                    value: u64::from(ms),
                    min: 1,
                    max: u64::from(MAX_DEADLINE_MS),
                });
            }
        }
        if let Some(us) = self.predict_us
            && (us == 0 || us > MAX_PREDICT_US)
        {
            return Err(LayerError::Range {
                field: "budgets.predict_us",
                value: u64::from(us),
                min: 1,
                max: u64::from(MAX_PREDICT_US),
            });
        }
        if self.queue_depth == 0 || self.queue_depth > MAX_QUEUE_DEPTH {
            return Err(LayerError::OutOfBounds {
                field: "budgets.queue_depth",
                value: u64::from(self.queue_depth),
                max: u64::from(MAX_QUEUE_DEPTH),
            });
        }
        if self.max_bytes == 0 || self.max_bytes > MAX_LAYER_BYTES {
            return Err(LayerError::OutOfBounds {
                field: "budgets.max_bytes",
                value: self.max_bytes,
                max: MAX_LAYER_BYTES,
            });
        }
        Ok(())
    }

    /// Content backend budgets: field 250 ms, related build 800 ms, query 50 ms.
    #[must_use]
    pub const fn content() -> Self {
        Self {
            query_ms: Some(50),
            build_ms: Some(800),
            update_ms: None,
            predict_us: None,
            debounce_ms: None,
            train_slice_ms: None,
            queue_depth: 16,
            max_bytes: 128 * 1024 * 1024,
        }
    }

    /// Content field budgets: build 250 ms, 32 MiB field cache.
    #[must_use]
    pub const fn field() -> Self {
        Self {
            query_ms: None,
            build_ms: Some(250),
            update_ms: None,
            predict_us: None,
            debounce_ms: None,
            train_slice_ms: None,
            queue_depth: 1,
            max_bytes: 32 * 1024 * 1024,
        }
    }

    /// Content map budgets: build 2 s, update 200 ms, debounce 500 ms, <= 2 MiB.
    #[must_use]
    pub const fn content_map() -> Self {
        Self {
            query_ms: Some(50),
            build_ms: Some(2000),
            update_ms: Some(200),
            predict_us: None,
            debounce_ms: Some(500),
            train_slice_ms: None,
            queue_depth: 1,
            max_bytes: 2 * 1024 * 1024,
        }
    }

    /// Heuristic experience budgets: suggestion query 50 ms, train slice 5 ms, queue 1.
    #[must_use]
    pub const fn experience_heuristics() -> Self {
        Self {
            query_ms: Some(50),
            build_ms: None,
            update_ms: None,
            predict_us: None,
            debounce_ms: Some(500),
            train_slice_ms: Some(5),
            queue_depth: 1,
            max_bytes: 4 * 1024 * 1024,
        }
    }

    /// Recurrent model budgets: query 50 ms, predict 100 µs, train slice 5 ms.
    #[must_use]
    pub const fn experience_model() -> Self {
        Self {
            query_ms: Some(50),
            build_ms: None,
            update_ms: None,
            predict_us: Some(100),
            debounce_ms: Some(500),
            train_slice_ms: Some(5),
            queue_depth: 1,
            max_bytes: 4 * 1024 * 1024,
        }
    }

    /// Output lane budgets: 15 ms key→speech target, bounded queue.
    #[must_use]
    pub const fn output() -> Self {
        Self {
            query_ms: Some(15),
            build_ms: None,
            update_ms: None,
            predict_us: None,
            debounce_ms: None,
            train_slice_ms: None,
            queue_depth: MAX_QUEUE_DEPTH,
            max_bytes: 1024 * 1024,
        }
    }
}

/// Descriptor of one layer instance (ADR-0039 §3.3).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LayerDescriptor {
    pub id: LayerId,
    pub kind: LayerKind,
    pub impl_version: (u16, u16),
    pub contracts: Vec<ContractVersion>,
    pub capabilities: Capabilities,
    pub privacy: Option<PrivacyClass>,
    pub replaceable: bool,
    pub budgets: LayerBudgets,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLayerDescriptor {
    id: LayerId,
    kind: LayerKind,
    impl_version: (u16, u16),
    contracts: Vec<ContractVersion>,
    capabilities: Capabilities,
    privacy: Option<PrivacyClass>,
    replaceable: bool,
    budgets: LayerBudgets,
}

impl LayerDescriptor {
    /// Validate the id/version/capabilities/contracts/budgets of a descriptor.
    ///
    /// # Errors
    /// Returns a typed error; the descriptor is rejected when its contract table is not
    /// canonical, its capability bits are unknown or its budgets are out of bounds.
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.impl_version == (0, 0) {
            return Err(LayerError::Malformed {
                field: "layer.impl_version",
                detail: "implementation version 0.0 is not allowed",
            });
        }
        if self.contracts.is_empty() || self.contracts.len() > MAX_CONTRACTS_PER_LAYER {
            return Err(LayerError::OutOfBounds {
                field: "layer.contracts",
                value: self.contracts.len() as u64,
                max: MAX_CONTRACTS_PER_LAYER as u64,
            });
        }
        for (i, contract) in self.contracts.iter().enumerate() {
            contract.validate()?;
            if let Some(prev) = i.checked_sub(1).and_then(|p| self.contracts.get(p)) {
                if contract == prev {
                    return Err(LayerError::DuplicateContractVersion(contract.to_string()));
                }
                if contract < prev {
                    return Err(LayerError::Unsorted);
                }
            }
        }
        self.capabilities.validate()?;
        self.budgets.validate()?;
        Ok(())
    }
}

impl<'de> Deserialize<'de> for LayerDescriptor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawLayerDescriptor::deserialize(deserializer)?;
        let descriptor = LayerDescriptor {
            id: raw.id,
            kind: raw.kind,
            impl_version: raw.impl_version,
            contracts: raw.contracts,
            capabilities: raw.capabilities,
            privacy: raw.privacy,
            replaceable: raw.replaceable,
            budgets: raw.budgets,
        };
        descriptor.validate().map_err(serde::de::Error::custom)?;
        Ok(descriptor)
    }
}

/// Typed degradation reason; every layer reports one of these instead of failing silently.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DegradeCode {
    Disabled,
    DisabledBySafeMode,
    Unavailable,
    Timeout,
    RevisionStale,
    ScopeGone,
    Revoked,
    Quota,
    UnverifiedPack,
    CheckpointCorrupt,
    CheckpointVersion,
    ModelDiverged,
    Unsupported,
    CpuPortableFallback,
}

impl DegradeCode {
    /// Every degradation code in ADR order.
    pub const ALL: [DegradeCode; 14] = [
        DegradeCode::Disabled,
        DegradeCode::DisabledBySafeMode,
        DegradeCode::Unavailable,
        DegradeCode::Timeout,
        DegradeCode::RevisionStale,
        DegradeCode::ScopeGone,
        DegradeCode::Revoked,
        DegradeCode::Quota,
        DegradeCode::UnverifiedPack,
        DegradeCode::CheckpointCorrupt,
        DegradeCode::CheckpointVersion,
        DegradeCode::ModelDiverged,
        DegradeCode::Unsupported,
        DegradeCode::CpuPortableFallback,
    ];
}

/// State machine of every optional layer (ADR-0039 §3.3). `generation` is named `gen` on the
/// wire because `gen` is a keyword in edition 2024.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum LayerState {
    Disabled,
    Starting,
    Ready {
        #[serde(rename = "gen")]
        generation: u64,
    },
    Degraded {
        reason: DegradeCode,
        serving: Option<u64>,
    },
    Failed {
        reason: DegradeCode,
    },
    Stopped,
}

impl LayerState {
    /// Events that drive the state machine.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            LayerState::Disabled => "disabled",
            LayerState::Starting => "starting",
            LayerState::Ready { .. } => "ready",
            LayerState::Degraded { .. } => "degraded",
            LayerState::Failed { .. } => "failed",
            LayerState::Stopped => "stopped",
        }
    }

    /// Current ready generation, if any (including a degraded `serving` generation).
    #[must_use]
    pub const fn serving_generation(self) -> Option<u64> {
        match self {
            LayerState::Ready { generation } => Some(generation),
            LayerState::Degraded { serving, .. } => serving,
            LayerState::Disabled
            | LayerState::Starting
            | LayerState::Failed { .. }
            | LayerState::Stopped => None,
        }
    }

    /// True while the layer is serving a ready generation.
    #[must_use]
    pub const fn is_serving(self) -> bool {
        self.serving_generation().is_some()
    }

    /// Apply one event exhaustively according to the ADR-0039 §3.3 transition table.
    ///
    /// # Errors
    /// Returns [`LayerError::InvalidTransition`] for a transition not in the table, or a
    /// malformed generation (zero, overflow).
    pub fn step(self, event: LayerEvent) -> Result<LayerState, LayerError> {
        match self {
            LayerState::Disabled => match event {
                LayerEvent::Enable => Ok(LayerState::Starting),
                LayerEvent::Disable | LayerEvent::SafeModeEnter | LayerEvent::Reset => {
                    Ok(LayerState::Disabled)
                }
                LayerEvent::ScopeGone | LayerEvent::Stop => Ok(LayerState::Stopped),
                other => Err(LayerError::InvalidTransition {
                    from: self,
                    event: other,
                }),
            },
            LayerState::Starting => match event {
                LayerEvent::InitReady { generation } => ready(generation),
                LayerEvent::InitFailed { reason }
                | LayerEvent::Fault { reason }
                | LayerEvent::RetryFailed { reason } => Ok(LayerState::Degraded {
                    reason,
                    serving: None,
                }),
                LayerEvent::Revoked => Ok(LayerState::Degraded {
                    reason: DegradeCode::Revoked,
                    serving: None,
                }),
                LayerEvent::Disable | LayerEvent::SafeModeEnter | LayerEvent::Reset => {
                    Ok(LayerState::Disabled)
                }
                LayerEvent::ScopeGone | LayerEvent::Stop => Ok(LayerState::Stopped),
                other => Err(LayerError::InvalidTransition {
                    from: self,
                    event: other,
                }),
            },
            LayerState::Ready { generation } => match event {
                LayerEvent::RefreshDone => {
                    let next = generation.checked_add(1).ok_or(LayerError::Malformed {
                        field: "layer.generation",
                        detail: "generation overflow",
                    })?;
                    Ok(LayerState::Ready { generation: next })
                }
                LayerEvent::Fault { reason } => Ok(LayerState::Degraded {
                    reason,
                    serving: Some(generation),
                }),
                LayerEvent::Revoked => Ok(LayerState::Degraded {
                    reason: DegradeCode::Revoked,
                    serving: None,
                }),
                LayerEvent::Disable | LayerEvent::SafeModeEnter | LayerEvent::Reset => {
                    Ok(LayerState::Disabled)
                }
                LayerEvent::ScopeGone | LayerEvent::Stop => Ok(LayerState::Stopped),
                other => Err(LayerError::InvalidTransition {
                    from: self,
                    event: other,
                }),
            },
            LayerState::Degraded { serving, .. } => match event {
                LayerEvent::RecoverReady { generation } => {
                    if generation == 0 {
                        return Err(LayerError::BelowMinimum {
                            field: "layer.generation",
                            value: 0,
                            min: 1,
                        });
                    }
                    if let Some(old) = serving
                        && generation <= old
                    {
                        return Err(LayerError::Malformed {
                            field: "layer.generation",
                            detail: "recovery generation must advance past serving generation",
                        });
                    }
                    Ok(LayerState::Ready { generation })
                }
                LayerEvent::RetryFailed { reason } | LayerEvent::Fault { reason } => {
                    Ok(LayerState::Degraded { reason, serving })
                }
                LayerEvent::Revoked => Ok(LayerState::Degraded {
                    reason: DegradeCode::Revoked,
                    serving: None,
                }),
                LayerEvent::Disable | LayerEvent::SafeModeEnter | LayerEvent::Reset => {
                    Ok(LayerState::Disabled)
                }
                LayerEvent::ScopeGone | LayerEvent::Stop => Ok(LayerState::Stopped),
                other => Err(LayerError::InvalidTransition {
                    from: self,
                    event: other,
                }),
            },
            LayerState::Failed { .. } => match event {
                LayerEvent::RecoverReady { generation } => ready(generation),
                LayerEvent::RetryFailed { reason } => Ok(LayerState::Failed { reason }),
                LayerEvent::Revoked => Ok(LayerState::Failed {
                    reason: DegradeCode::Revoked,
                }),
                LayerEvent::Disable | LayerEvent::SafeModeEnter | LayerEvent::Reset => {
                    Ok(LayerState::Disabled)
                }
                LayerEvent::ScopeGone | LayerEvent::Stop => Ok(LayerState::Stopped),
                other => Err(LayerError::InvalidTransition {
                    from: self,
                    event: other,
                }),
            },
            LayerState::Stopped => match event {
                LayerEvent::Disable
                | LayerEvent::SafeModeEnter
                | LayerEvent::Reset
                | LayerEvent::Stop => Ok(LayerState::Disabled),
                LayerEvent::ScopeGone => Ok(LayerState::Stopped),
                other => Err(LayerError::InvalidTransition {
                    from: self,
                    event: other,
                }),
            },
        }
    }
}

fn ready(generation: u64) -> Result<LayerState, LayerError> {
    if generation == 0 {
        Err(LayerError::BelowMinimum {
            field: "layer.generation",
            value: 0,
            min: 1,
        })
    } else {
        Ok(LayerState::Ready { generation })
    }
}

/// Events of the layer state machine (ADR-0039 §3.3 transition table).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LayerEvent {
    Enable,
    Disable,
    SafeModeEnter,
    InitReady { generation: u64 },
    InitFailed { reason: DegradeCode },
    RefreshDone,
    Fault { reason: DegradeCode },
    Revoked,
    RecoverReady { generation: u64 },
    RetryFailed { reason: DegradeCode },
    Reset,
    ScopeGone,
    Stop,
}

/// Saturating counters of one layer (counts/bytes/versions only; no content or text).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerCounters {
    pub queries: u64,
    pub timeouts: u64,
    pub faults: u64,
    pub revoked: u64,
    pub restarts: u64,
    pub stale_dropped: u64,
    pub bytes: u64,
}

impl LayerCounters {
    fn bump(counter: &mut u64, by: u64) {
        *counter = counter.saturating_add(by);
    }

    /// Record a query.
    pub fn record_query(&mut self) {
        Self::bump(&mut self.queries, 1);
    }

    /// Record a dropped stale reply.
    pub fn record_stale(&mut self) {
        Self::bump(&mut self.stale_dropped, 1);
    }
}

/// Health/status view of one registered layer (diagnostics/explain).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerStatus {
    pub descriptor_id: LayerId,
    pub kind: LayerKind,
    pub impl_version: (u16, u16),
    pub state: LayerState,
    pub counters: LayerCounters,
}

impl LayerStatus {
    fn new(descriptor: &LayerDescriptor, state: LayerState) -> Self {
        Self {
            descriptor_id: descriptor.id.clone(),
            kind: descriptor.kind,
            impl_version: descriptor.impl_version,
            state,
            counters: LayerCounters::default(),
        }
    }

    /// Apply an event to the state machine and update saturating counters.
    ///
    /// # Errors
    /// Returns the transition error; the status is unchanged on error.
    pub fn transition(&mut self, event: LayerEvent) -> Result<LayerState, LayerError> {
        let previous = self.state;
        let next = previous.step(event)?;
        self.state = next;
        match event {
            LayerEvent::Fault { reason } => {
                LayerCounters::bump(&mut self.counters.faults, 1);
                if reason == DegradeCode::Timeout {
                    LayerCounters::bump(&mut self.counters.timeouts, 1);
                }
            }
            LayerEvent::RetryFailed { .. } | LayerEvent::InitFailed { .. } => {
                LayerCounters::bump(&mut self.counters.faults, 1);
            }
            LayerEvent::Revoked => LayerCounters::bump(&mut self.counters.revoked, 1),
            LayerEvent::RecoverReady { .. }
                if matches!(
                    previous,
                    LayerState::Degraded { .. } | LayerState::Failed { .. }
                ) =>
            {
                LayerCounters::bump(&mut self.counters.restarts, 1);
            }
            LayerEvent::Enable
            | LayerEvent::Disable
            | LayerEvent::SafeModeEnter
            | LayerEvent::InitReady { .. }
            | LayerEvent::RefreshDone
            | LayerEvent::RecoverReady { .. }
            | LayerEvent::Reset
            | LayerEvent::ScopeGone
            | LayerEvent::Stop => {}
        }
        Ok(next)
    }
}

/// Deterministic diagnostics view of all registered layers (sorted by DAG rank then id).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerHealth {
    pub layers: Vec<LayerStatus>,
}

impl LayerHealth {
    /// Validate that the health list is sorted and has no duplicate ids.
    ///
    /// # Errors
    /// Returns [`LayerError::Unsorted`] or [`LayerError::DuplicateLayer`].
    pub fn validate(&self) -> Result<(), LayerError> {
        for (i, status) in self.layers.iter().enumerate() {
            if let Some(prev) = i.checked_sub(1).and_then(|p| self.layers.get(p)) {
                if prev.descriptor_id == status.descriptor_id {
                    return Err(LayerError::DuplicateLayer(status.descriptor_id.to_string()));
                }
                let prev_key = (prev.kind.rank(), prev.descriptor_id.as_str());
                let key = (status.kind.rank(), status.descriptor_id.as_str());
                if key < prev_key {
                    return Err(LayerError::Unsorted);
                }
            }
        }
        Ok(())
    }

    /// Layers currently serving a ready generation, in deterministic order.
    #[must_use]
    pub fn active_layers(&self) -> Vec<&LayerStatus> {
        self.layers
            .iter()
            .filter(|status| status.state.is_serving())
            .collect()
    }
}

/// Registry of layer descriptors and their live status (deterministic ordering via `BTreeMap`).
#[derive(Clone, Debug, Default)]
pub struct LayerRegistry {
    descriptors: BTreeMap<LayerId, LayerDescriptor>,
    statuses: BTreeMap<LayerId, LayerStatus>,
}

impl LayerRegistry {
    /// Empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new descriptor in state `Disabled`.
    ///
    /// # Errors
    /// Returns [`LayerError::DuplicateLayer`] if the id exists, or a descriptor validation error.
    pub fn insert(&mut self, descriptor: LayerDescriptor) -> Result<(), LayerError> {
        self.insert_with_state(descriptor, LayerState::Disabled)
    }

    /// Register a new descriptor with an explicit initial state.
    ///
    /// # Errors
    /// Returns [`LayerError::DuplicateLayer`] if the id exists, or a descriptor validation error.
    pub fn insert_with_state(
        &mut self,
        descriptor: LayerDescriptor,
        state: LayerState,
    ) -> Result<(), LayerError> {
        descriptor.validate()?;
        if self.descriptors.contains_key(&descriptor.id) {
            return Err(LayerError::DuplicateLayer(descriptor.id.to_string()));
        }
        let status = LayerStatus::new(&descriptor, state);
        self.statuses.insert(descriptor.id.clone(), status);
        self.descriptors.insert(descriptor.id.clone(), descriptor);
        Ok(())
    }

    /// Swap the implementation behind one contract: the kind and contract table must stay
    /// identical, the layer id and state are preserved, and the caller-visible contract does
    /// not change (ADR-0039 LC-1/LC-9).
    ///
    /// # Errors
    /// Returns [`LayerError::UnknownLayer`], a validation error or
    /// [`LayerError::ContractSwapMismatch`].
    pub fn replace(&mut self, descriptor: LayerDescriptor) -> Result<(), LayerError> {
        descriptor.validate()?;
        let Some(existing) = self.descriptors.get(&descriptor.id) else {
            return Err(LayerError::UnknownLayer(descriptor.id.to_string()));
        };
        if existing.kind != descriptor.kind {
            return Err(LayerError::ContractSwapMismatch {
                layer: descriptor.id.to_string(),
                detail: "kind differs",
            });
        }
        if existing.contracts != descriptor.contracts {
            return Err(LayerError::ContractSwapMismatch {
                layer: descriptor.id.to_string(),
                detail: "contract table differs",
            });
        }
        if let Some(status) = self.statuses.get_mut(&descriptor.id) {
            status.impl_version = descriptor.impl_version;
            status.kind = descriptor.kind;
        }
        self.descriptors.insert(descriptor.id.clone(), descriptor);
        Ok(())
    }

    /// Apply a state-machine event to one layer.
    ///
    /// # Errors
    /// Returns [`LayerError::UnknownLayer`] or the transition error.
    pub fn apply(&mut self, id: &LayerId, event: LayerEvent) -> Result<LayerState, LayerError> {
        let Some(status) = self.statuses.get_mut(id) else {
            return Err(LayerError::UnknownLayer(id.to_string()));
        };
        status.transition(event)
    }

    /// Descriptor of one layer.
    #[must_use]
    pub fn descriptor(&self, id: &LayerId) -> Option<&LayerDescriptor> {
        self.descriptors.get(id)
    }

    /// State of one layer.
    #[must_use]
    pub fn state(&self, id: &LayerId) -> Option<LayerState> {
        self.statuses.get(id).map(|s| s.state)
    }

    /// Mutable status of one layer.
    pub fn status_mut(&mut self, id: &LayerId) -> Option<&mut LayerStatus> {
        self.statuses.get_mut(id)
    }

    /// Deterministic health view, sorted by DAG rank then layer id.
    #[must_use]
    pub fn health(&self) -> LayerHealth {
        let mut layers: Vec<LayerStatus> = self.statuses.values().cloned().collect();
        layers.sort_by(|a, b| {
            (a.kind.rank(), &a.descriptor_id).cmp(&(b.kind.rank(), &b.descriptor_id))
        });
        LayerHealth { layers }
    }

    /// Number of registered layers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.descriptors.len()
    }

    /// True when no layer is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.descriptors.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::{CONTENT_V1, EXP_V1, FACT_V1, FIELD_V1, OUTPUT_V1, PRES_V1};

    fn lid(id: &'static str) -> LayerId {
        LayerId::new(id).unwrap()
    }

    fn descriptor(id: &'static str, kind: LayerKind) -> LayerDescriptor {
        let (contracts, budgets) = match kind {
            LayerKind::Content => (vec![CONTENT_V1], LayerBudgets::content()),
            LayerKind::Field => (vec![FIELD_V1], LayerBudgets::field()),
            LayerKind::Experience => (vec![EXP_V1], LayerBudgets::experience_heuristics()),
            LayerKind::Map => (vec![EXP_V1], LayerBudgets::content_map()),
            LayerKind::Presentation => (vec![PRES_V1], LayerBudgets::output()),
            LayerKind::Output => (vec![OUTPUT_V1], LayerBudgets::output()),
            LayerKind::Source | LayerKind::Ingestion => (vec![FACT_V1], LayerBudgets::field()),
            LayerKind::Snapshot => (vec![crate::version::GRAPH_V1], LayerBudgets::field()),
        };
        LayerDescriptor {
            id: lid(id),
            kind,
            impl_version: (1, 0),
            contracts,
            capabilities: Capabilities::ALL,
            privacy: Some(PrivacyClass::Secret),
            replaceable: true,
            budgets,
        }
    }

    fn all_events() -> Vec<LayerEvent> {
        vec![
            LayerEvent::Enable,
            LayerEvent::Disable,
            LayerEvent::SafeModeEnter,
            LayerEvent::InitReady { generation: 1 },
            LayerEvent::InitFailed {
                reason: DegradeCode::Unavailable,
            },
            LayerEvent::RefreshDone,
            LayerEvent::Fault {
                reason: DegradeCode::Timeout,
            },
            LayerEvent::Revoked,
            LayerEvent::RecoverReady { generation: 2 },
            LayerEvent::RetryFailed {
                reason: DegradeCode::Quota,
            },
            LayerEvent::Reset,
            LayerEvent::ScopeGone,
            LayerEvent::Stop,
        ]
    }

    fn all_states() -> Vec<LayerState> {
        vec![
            LayerState::Disabled,
            LayerState::Starting,
            LayerState::Ready { generation: 3 },
            LayerState::Degraded {
                reason: DegradeCode::Timeout,
                serving: Some(3),
            },
            LayerState::Degraded {
                reason: DegradeCode::Unavailable,
                serving: None,
            },
            LayerState::Failed {
                reason: DegradeCode::Unsupported,
            },
            LayerState::Stopped,
        ]
    }

    #[test]
    fn layer_id_validation_and_serde() {
        for good in [
            "content.views.hash",
            "experience.heuristics",
            "map",
            "a.b_c-d",
        ] {
            let id = LayerId::new(good).unwrap();
            assert_eq!(id.as_str(), good);
        }
        for bad in [
            "",
            "Upper",
            " space",
            "slash/id",
            &"x".repeat(MAX_LAYER_ID_LEN + 1),
        ] {
            assert!(LayerId::owned(bad.to_owned()).is_err(), "{bad:?}");
        }
        let id = lid("content.views.hash");
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"content.views.hash\"");
        assert_eq!(serde_json::from_str::<LayerId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<LayerId>("\"Bad Id\"").is_err());
    }

    #[test]
    fn layer_kinds_cover_the_dag_levels() {
        assert_eq!(LayerKind::ALL.len(), LayerLevel::ALL.len());
        for (i, kind) in LayerKind::ALL.iter().enumerate() {
            assert_eq!(kind.level(), LayerLevel::ALL[i]);
            assert_eq!(kind.rank(), u8::try_from(i).unwrap());
            assert_eq!(kind.level().rank(), kind.rank());
            assert_eq!(kind.level().name(), kind.level().name());
        }
        for level in LayerLevel::ALL {
            let json = serde_json::to_string(&level).unwrap();
            assert_eq!(serde_json::from_str::<LayerLevel>(&json).unwrap(), level);
            assert_eq!(json, format!("\"{}\"", level.name()));
        }
        for kind in LayerKind::ALL {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(serde_json::from_str::<LayerKind>(&json).unwrap(), kind);
            assert_eq!(
                kind.is_optional_advisory(),
                matches!(
                    kind,
                    LayerKind::Content | LayerKind::Experience | LayerKind::Map
                )
            );
        }
    }

    #[test]
    fn budgets_match_the_adr_defaults_and_validate_bounds() {
        let content = LayerBudgets::content();
        assert_eq!(content.query_ms, Some(50));
        assert_eq!(content.build_ms, Some(800));
        assert_eq!(LayerBudgets::field().build_ms, Some(250));
        let map = LayerBudgets::content_map();
        assert_eq!(map.build_ms, Some(2000));
        assert_eq!(map.update_ms, Some(200));
        assert_eq!(map.debounce_ms, Some(500));
        assert_eq!(map.max_bytes, 2 * 1024 * 1024);
        assert_eq!(LayerBudgets::experience_heuristics().query_ms, Some(50));
        assert_eq!(
            LayerBudgets::experience_heuristics().train_slice_ms,
            Some(5)
        );
        assert_eq!(LayerBudgets::experience_model().predict_us, Some(100));
        for b in [
            LayerBudgets::content(),
            LayerBudgets::field(),
            LayerBudgets::content_map(),
            LayerBudgets::experience_heuristics(),
            LayerBudgets::experience_model(),
            LayerBudgets::output(),
        ] {
            b.validate().unwrap();
        }
        let mut bad = LayerBudgets::content();
        bad.query_ms = Some(0);
        assert!(bad.validate().is_err());
        bad.query_ms = Some(MAX_DEADLINE_MS + 1);
        assert!(bad.validate().is_err());
        let mut bad = LayerBudgets::content();
        bad.queue_depth = 0;
        assert!(bad.validate().is_err());
        bad.queue_depth = MAX_QUEUE_DEPTH + 1;
        assert!(bad.validate().is_err());
        let mut bad = LayerBudgets::content();
        bad.max_bytes = 0;
        assert!(bad.validate().is_err());
        bad.max_bytes = MAX_LAYER_BYTES + 1;
        assert!(bad.validate().is_err());
        let mut bad = LayerBudgets::experience_model();
        bad.predict_us = Some(MAX_PREDICT_US + 1);
        assert!(bad.validate().is_err());
    }

    #[test]
    fn descriptor_roundtrip_and_validation() {
        let desc = descriptor("content.views.hash", LayerKind::Content);
        desc.validate().unwrap();
        let json = serde_json::to_string(&desc).unwrap();
        let back: LayerDescriptor = serde_json::from_str(&json).unwrap();
        assert_eq!(back, desc);

        let mut bad = desc.clone();
        bad.impl_version = (0, 0);
        assert!(bad.validate().is_err());
        let mut bad = desc.clone();
        bad.contracts = vec![CONTENT_V1, CONTENT_V1];
        assert!(bad.validate().is_err());
        let mut bad = desc.clone();
        bad.contracts = vec![PRES_V1, CONTENT_V1];
        assert!(bad.validate().is_err());
        let mut bad = desc.clone();
        bad.capabilities = Capabilities(1 << 31);
        assert!(bad.validate().is_err());
        let mut bad = desc.clone();
        bad.budgets.query_ms = Some(0);
        assert!(bad.validate().is_err());
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("extra".to_owned(), serde_json::Value::Bool(true));
        assert!(serde_json::from_str::<LayerDescriptor>(&value.to_string()).is_err());
    }

    #[test]
    #[allow(clippy::unnested_or_patterns, clippy::match_same_arms)]
    fn state_machine_matches_the_adr_table_exhaustively() {
        // Every (state, event) pair either returns a table-allowed state or a typed error.
        for state in all_states() {
            for event in all_events() {
                let result = state.step(event);
                match (state, event) {
                    (LayerState::Disabled, LayerEvent::Enable) => {
                        assert_eq!(result, Ok(LayerState::Starting));
                    }
                    (LayerState::Disabled, LayerEvent::Disable)
                    | (LayerState::Disabled, LayerEvent::SafeModeEnter)
                    | (LayerState::Disabled, LayerEvent::Reset) => {
                        assert_eq!(result, Ok(LayerState::Disabled));
                    }
                    (LayerState::Disabled, LayerEvent::ScopeGone)
                    | (LayerState::Disabled, LayerEvent::Stop) => {
                        assert_eq!(result, Ok(LayerState::Stopped));
                    }
                    (LayerState::Starting, LayerEvent::InitReady { generation }) => {
                        assert_eq!(result, Ok(LayerState::Ready { generation }));
                    }
                    (LayerState::Starting, LayerEvent::InitFailed { reason })
                    | (LayerState::Starting, LayerEvent::Fault { reason })
                    | (LayerState::Starting, LayerEvent::RetryFailed { reason }) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Degraded {
                                reason,
                                serving: None
                            })
                        );
                    }
                    (LayerState::Starting, LayerEvent::Revoked) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Degraded {
                                reason: DegradeCode::Revoked,
                                serving: None
                            })
                        );
                    }
                    (LayerState::Starting, LayerEvent::Disable)
                    | (LayerState::Starting, LayerEvent::SafeModeEnter)
                    | (LayerState::Starting, LayerEvent::Reset) => {
                        assert_eq!(result, Ok(LayerState::Disabled));
                    }
                    (LayerState::Starting, LayerEvent::ScopeGone)
                    | (LayerState::Starting, LayerEvent::Stop) => {
                        assert_eq!(result, Ok(LayerState::Stopped));
                    }
                    (LayerState::Ready { generation }, LayerEvent::RefreshDone) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Ready {
                                generation: generation + 1
                            })
                        );
                    }
                    (LayerState::Ready { generation }, LayerEvent::Fault { reason }) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Degraded {
                                reason,
                                serving: Some(generation)
                            })
                        );
                    }
                    (LayerState::Ready { .. }, LayerEvent::Revoked) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Degraded {
                                reason: DegradeCode::Revoked,
                                serving: None
                            })
                        );
                    }
                    (LayerState::Ready { .. }, LayerEvent::Disable)
                    | (LayerState::Ready { .. }, LayerEvent::SafeModeEnter)
                    | (LayerState::Ready { .. }, LayerEvent::Reset) => {
                        assert_eq!(result, Ok(LayerState::Disabled));
                    }
                    (LayerState::Ready { .. }, LayerEvent::ScopeGone)
                    | (LayerState::Ready { .. }, LayerEvent::Stop) => {
                        assert_eq!(result, Ok(LayerState::Stopped));
                    }
                    (
                        LayerState::Degraded { serving, .. },
                        LayerEvent::RecoverReady { generation },
                    ) => {
                        if let Some(old) = serving
                            && generation <= old
                        {
                            assert!(matches!(result, Err(LayerError::Malformed { .. })));
                        } else {
                            assert_eq!(result, Ok(LayerState::Ready { generation }));
                        }
                    }
                    (LayerState::Degraded { serving, .. }, LayerEvent::RetryFailed { reason })
                    | (LayerState::Degraded { serving, .. }, LayerEvent::Fault { reason }) => {
                        assert_eq!(result, Ok(LayerState::Degraded { reason, serving }));
                    }
                    (LayerState::Degraded { .. }, LayerEvent::Revoked) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Degraded {
                                reason: DegradeCode::Revoked,
                                serving: None
                            })
                        );
                    }
                    (LayerState::Degraded { .. }, LayerEvent::Disable)
                    | (LayerState::Degraded { .. }, LayerEvent::SafeModeEnter)
                    | (LayerState::Degraded { .. }, LayerEvent::Reset) => {
                        assert_eq!(result, Ok(LayerState::Disabled));
                    }
                    (LayerState::Degraded { .. }, LayerEvent::ScopeGone)
                    | (LayerState::Degraded { .. }, LayerEvent::Stop) => {
                        assert_eq!(result, Ok(LayerState::Stopped));
                    }
                    (LayerState::Failed { .. }, LayerEvent::RecoverReady { generation }) => {
                        assert_eq!(result, Ok(LayerState::Ready { generation }));
                    }
                    (LayerState::Failed { .. }, LayerEvent::RetryFailed { reason }) => {
                        assert_eq!(result, Ok(LayerState::Failed { reason }));
                    }
                    (LayerState::Failed { .. }, LayerEvent::Revoked) => {
                        assert_eq!(
                            result,
                            Ok(LayerState::Failed {
                                reason: DegradeCode::Revoked
                            })
                        );
                    }
                    (LayerState::Failed { .. }, LayerEvent::Disable)
                    | (LayerState::Failed { .. }, LayerEvent::SafeModeEnter)
                    | (LayerState::Failed { .. }, LayerEvent::Reset) => {
                        assert_eq!(result, Ok(LayerState::Disabled));
                    }
                    (LayerState::Failed { .. }, LayerEvent::ScopeGone)
                    | (LayerState::Failed { .. }, LayerEvent::Stop) => {
                        assert_eq!(result, Ok(LayerState::Stopped));
                    }
                    (LayerState::Stopped, LayerEvent::Disable)
                    | (LayerState::Stopped, LayerEvent::SafeModeEnter)
                    | (LayerState::Stopped, LayerEvent::Reset)
                    | (LayerState::Stopped, LayerEvent::Stop) => {
                        assert_eq!(result, Ok(LayerState::Disabled));
                    }
                    (LayerState::Stopped, LayerEvent::ScopeGone) => {
                        assert_eq!(result, Ok(LayerState::Stopped));
                    }
                    (from, event) => {
                        assert_eq!(
                            result,
                            Err(LayerError::InvalidTransition { from, event }),
                            "{from:?} on {event:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn generation_and_recovery_edge_cases() {
        assert!(matches!(
            LayerState::Starting.step(LayerEvent::InitReady { generation: 0 }),
            Err(LayerError::BelowMinimum { .. })
        ));
        assert!(matches!(
            LayerState::Ready { generation: 3 }.step(LayerEvent::RefreshDone),
            Ok(LayerState::Ready { generation: 4 })
        ));
        assert!(matches!(
            LayerState::Ready {
                generation: u64::MAX
            }
            .step(LayerEvent::RefreshDone),
            Err(LayerError::Malformed { .. })
        ));
        let degraded = LayerState::Degraded {
            reason: DegradeCode::Timeout,
            serving: Some(5),
        };
        assert!(
            degraded
                .step(LayerEvent::RecoverReady { generation: 5 })
                .is_err()
        );
        assert_eq!(
            degraded.step(LayerEvent::RecoverReady { generation: 6 }),
            Ok(LayerState::Ready { generation: 6 })
        );
        let degraded_none = LayerState::Degraded {
            reason: DegradeCode::Unavailable,
            serving: None,
        };
        assert_eq!(
            degraded_none.step(LayerEvent::RecoverReady { generation: 1 }),
            Ok(LayerState::Ready { generation: 1 })
        );
    }

    #[test]
    fn state_json_roundtrip_and_unknown_fields() {
        for state in all_states() {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(serde_json::from_str::<LayerState>(&json).unwrap(), state);
        }
        let ready = serde_json::to_string(&LayerState::Ready { generation: 7 }).unwrap();
        assert!(ready.contains("\"gen\":7"), "{ready}");
        let with_unknown = r#"{"state":"ready","gen":7,"extra":1}"#;
        assert!(serde_json::from_str::<LayerState>(with_unknown).is_err());
        let bad_degrade = r#"{"state":"failed","reason":"bogus"}"#;
        assert!(serde_json::from_str::<LayerState>(bad_degrade).is_err());
        for code in DegradeCode::ALL {
            let json = serde_json::to_string(&code).unwrap();
            assert_eq!(serde_json::from_str::<DegradeCode>(&json).unwrap(), code);
        }
    }

    #[test]
    fn registry_order_state_counters_and_swap() {
        let mut reg = LayerRegistry::new();
        assert!(reg.is_empty());
        reg.insert(descriptor("experience.heuristics", LayerKind::Experience))
            .unwrap();
        reg.insert(descriptor("content.views.hash", LayerKind::Content))
            .unwrap();
        reg.insert(descriptor("field.main", LayerKind::Field))
            .unwrap();
        assert_eq!(reg.len(), 3);
        let id = lid("content.views.hash");
        assert!(matches!(
            reg.insert(descriptor("content.views.hash", LayerKind::Content)),
            Err(LayerError::DuplicateLayer(_))
        ));
        assert_eq!(reg.state(&id), Some(LayerState::Disabled));

        reg.apply(&id, LayerEvent::Enable).unwrap();
        reg.apply(&id, LayerEvent::InitReady { generation: 2 })
            .unwrap();
        assert_eq!(reg.state(&id), Some(LayerState::Ready { generation: 2 }));
        reg.apply(
            &id,
            LayerEvent::Fault {
                reason: DegradeCode::Timeout,
            },
        )
        .unwrap();
        assert_eq!(
            reg.state(&id),
            Some(LayerState::Degraded {
                reason: DegradeCode::Timeout,
                serving: Some(2)
            })
        );
        let status = reg.status_mut(&id).unwrap();
        assert_eq!(status.counters.faults, 1);
        assert_eq!(status.counters.timeouts, 1);
        status.counters.record_query();
        status.counters.record_stale();
        assert_eq!(status.counters.queries, 1);
        assert_eq!(status.counters.stale_dropped, 1);
        reg.apply(&id, LayerEvent::RecoverReady { generation: 3 })
            .unwrap();
        assert_eq!(reg.state(&id), Some(LayerState::Ready { generation: 3 }));
        assert_eq!(reg.status_mut(&id).unwrap().counters.restarts, 1);

        let health = reg.health();
        health.validate().unwrap();
        let order: Vec<&str> = health
            .layers
            .iter()
            .map(|s| s.descriptor_id.as_str())
            .collect();
        assert_eq!(
            order,
            vec!["content.views.hash", "field.main", "experience.heuristics"]
        );
        assert_eq!(health.active_layers().len(), 1);
        let json = serde_json::to_string(&health).unwrap();
        let back: LayerHealth = serde_json::from_str(&json).unwrap();
        assert_eq!(back, health);

        // Swapping the implementation keeps contract and state.
        let mut swapped = descriptor("content.views.hash", LayerKind::Content);
        swapped.impl_version = (1, 2);
        reg.replace(swapped).unwrap();
        assert_eq!(reg.descriptor(&id).unwrap().impl_version, (1, 2));
        assert_eq!(reg.state(&id), Some(LayerState::Ready { generation: 3 }));
        let mut mismatch = descriptor("content.views.hash", LayerKind::Content);
        mismatch.contracts = vec![EXP_V1];
        assert!(matches!(
            reg.replace(mismatch),
            Err(LayerError::ContractSwapMismatch { .. })
        ));
        let mut wrong_kind = descriptor("content.views.hash", LayerKind::Map);
        assert!(matches!(
            reg.replace(wrong_kind.clone()),
            Err(LayerError::ContractSwapMismatch { .. })
        ));
        wrong_kind.id = lid("missing");
        assert!(matches!(
            reg.replace(wrong_kind),
            Err(LayerError::UnknownLayer(_))
        ));
        assert!(matches!(
            reg.apply(&lid("missing"), LayerEvent::Enable),
            Err(LayerError::UnknownLayer(_))
        ));
    }

    #[test]
    fn health_validation_catches_unsorted_and_duplicate() {
        let mut reg = LayerRegistry::new();
        reg.insert(descriptor("content.a", LayerKind::Content))
            .unwrap();
        reg.insert(descriptor("content.b", LayerKind::Content))
            .unwrap();
        let health = reg.health();
        let mut unsorted = health.clone();
        unsorted.layers.reverse();
        assert!(matches!(unsorted.validate(), Err(LayerError::Unsorted)));
        let mut duplicate = health;
        duplicate.layers.push(duplicate.layers[1].clone());
        assert!(matches!(
            duplicate.validate(),
            Err(LayerError::DuplicateLayer(_))
        ));
    }
}
