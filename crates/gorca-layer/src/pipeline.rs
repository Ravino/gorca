// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer pipeline contracts: declared inputs/outputs, envelope grants, fault isolation,
//! backpressure, cancellation and no-blocking execution rules (ADR-0039 §3.2–§3.4, LC-1..LC-5).
//!
//! A layer declares its contracts and envelope families, its fallback policy, deadlines
//! (through [`LayerDescriptor::budgets`]) and execution path. Validation rejects any layer
//! that declares an input/output it is not allowed to touch, runs an optional layer on the
//! key→speech path, or omits a bounded queue/deadline.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::bounds::{
    MAX_CANCEL_STRIDE, MAX_QUEUE_DEPTH, MAX_RESTART_BACKOFF_MS, MAX_RESTARTS, MIN_CANCEL_STRIDE,
    MIN_RESTART_BACKOFF_MS,
};
use crate::envelope::{Envelope, EnvelopeFamily};
use crate::error::LayerError;
use crate::layer::{LayerDescriptor, LayerKind};
use crate::privacy::{HashedScopeKey, PrivacyMark};
use crate::version::ContractId;

/// Bit set of contract ids declared by a layer (deterministic bit order = [`ContractId::ALL`]).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContractSet(pub u16);

impl ContractSet {
    pub const EMPTY: ContractSet = ContractSet(0);
    /// All bits of the eleven contract ids.
    pub const ALL: ContractSet = ContractSet((1 << ContractId::ALL.len()) - 1);

    /// Empty set.
    #[must_use]
    pub const fn new() -> Self {
        Self::EMPTY
    }

    const fn bit(id: ContractId) -> u16 {
        1u16 << id.index()
    }

    /// Set of one contract id.
    #[must_use]
    pub const fn of(id: ContractId) -> Self {
        Self(Self::bit(id))
    }

    /// Set from a slice of contract ids.
    #[must_use]
    pub fn from_ids(ids: &[ContractId]) -> Self {
        ids.iter().fold(Self::EMPTY, |set, id| set.with_id(*id))
    }

    /// Add a contract id.
    #[must_use]
    pub const fn with_id(self, id: ContractId) -> Self {
        Self(self.0 | Self::bit(id))
    }

    /// Union of two sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// True when `id` is present.
    #[must_use]
    pub const fn contains_id(self, id: ContractId) -> bool {
        self.0 & Self::bit(id) != 0
    }

    /// True when `self` is a subset of `other`.
    #[must_use]
    pub const fn is_subset_of(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    /// True when no contract is present.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Raw bits.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Contract ids in canonical order.
    #[must_use]
    pub fn ids(self) -> Vec<ContractId> {
        ContractId::ALL
            .iter()
            .copied()
            .filter(|id| self.contains_id(*id))
            .collect()
    }

    /// Validate that no unknown bit is set.
    ///
    /// # Errors
    /// Returns [`LayerError::Malformed`] for unknown bits.
    pub fn validate(self) -> Result<(), LayerError> {
        if self.0 & !Self::ALL.0 != 0 {
            Err(LayerError::Malformed {
                field: "contract_set",
                detail: "unknown contract bits",
            })
        } else {
            Ok(())
        }
    }
}

/// Bit set of envelope families.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FamilySet(pub u8);

impl FamilySet {
    pub const EMPTY: FamilySet = FamilySet(0);
    /// All four families.
    pub const ALL: FamilySet = FamilySet(0x0f);

    const fn bit(family: EnvelopeFamily) -> u8 {
        1u8 << family.index()
    }

    /// Set of one family.
    #[must_use]
    pub const fn of(family: EnvelopeFamily) -> Self {
        Self(Self::bit(family))
    }

    /// Set from a slice of families.
    #[must_use]
    pub fn from_families(families: &[EnvelopeFamily]) -> Self {
        families
            .iter()
            .fold(Self::EMPTY, |set, family| set.with_family(*family))
    }

    /// Add a family.
    #[must_use]
    pub const fn with_family(self, family: EnvelopeFamily) -> Self {
        Self(self.0 | Self::bit(family))
    }

    /// True when `family` is present.
    #[must_use]
    pub const fn contains(self, family: EnvelopeFamily) -> bool {
        self.0 & Self::bit(family) != 0
    }

    /// True when `self` is a subset of `other`.
    #[must_use]
    pub const fn is_subset_of(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    /// True when empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Raw bits.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Families in canonical order.
    #[must_use]
    pub fn families(self) -> Vec<EnvelopeFamily> {
        EnvelopeFamily::ALL
            .iter()
            .copied()
            .filter(|family| self.contains(*family))
            .collect()
    }

    /// Validate that no unknown bit is set.
    ///
    /// # Errors
    /// Returns [`LayerError::Malformed`] for unknown bits.
    pub fn validate(self) -> Result<(), LayerError> {
        if self.0 & !Self::ALL.0 != 0 {
            Err(LayerError::Malformed {
                field: "family_set",
                detail: "unknown envelope family bits",
            })
        } else {
            Ok(())
        }
    }
}

/// Envelope families a layer consumes and produces.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopeGrants {
    pub consume: FamilySet,
    pub produce: FamilySet,
}

impl EnvelopeGrants {
    fn validate(self) -> Result<(), LayerError> {
        self.consume.validate()?;
        self.produce.validate()
    }
}

/// Contracts a layer consumes and produces, plus its envelope-family grants.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerIo {
    pub consumes: ContractSet,
    pub produces: ContractSet,
    pub grants: EnvelopeGrants,
}

impl LayerIo {
    fn validate(self) -> Result<(), LayerError> {
        self.consumes.validate()?;
        self.produces.validate()?;
        self.grants.validate()
    }
}

/// Allowed contract inputs for a layer kind (ADR-0039 §3.1).
#[must_use]
pub const fn allowed_inputs(kind: LayerKind) -> ContractSet {
    match kind {
        LayerKind::Source => ContractSet::EMPTY,
        LayerKind::Ingestion => {
            ContractSet::of(ContractId::Fact).union(ContractSet::of(ContractId::Intent))
        }
        LayerKind::Snapshot => ContractSet::of(ContractId::Fact),
        LayerKind::Content => {
            ContractSet::of(ContractId::Graph).union(ContractSet::of(ContractId::Weights))
        }
        LayerKind::Field => ContractSet::of(ContractId::Graph),
        LayerKind::Experience => {
            ContractSet::of(ContractId::Graph).union(ContractSet::of(ContractId::Exp))
        }
        LayerKind::Map => ContractSet::of(ContractId::Graph)
            .union(ContractSet::of(ContractId::Content))
            .union(ContractSet::of(ContractId::Exp)),
        LayerKind::Presentation => ContractSet::of(ContractId::Graph)
            .union(ContractSet::of(ContractId::Content))
            .union(ContractSet::of(ContractId::Field))
            .union(ContractSet::of(ContractId::Exp))
            .union(ContractSet::of(ContractId::Map)),
        LayerKind::Output => {
            ContractSet::of(ContractId::Pres).union(ContractSet::of(ContractId::Field))
        }
    }
}

/// Allowed contract outputs for a layer kind (ADR-0039 §3.1).
#[must_use]
pub const fn allowed_outputs(kind: LayerKind) -> ContractSet {
    match kind {
        LayerKind::Source | LayerKind::Ingestion => {
            ContractSet::of(ContractId::Fact).union(ContractSet::of(ContractId::Intent))
        }
        LayerKind::Snapshot => ContractSet::of(ContractId::Graph),
        LayerKind::Content => ContractSet::of(ContractId::Content),
        LayerKind::Field => ContractSet::of(ContractId::Field),
        LayerKind::Experience => ContractSet::of(ContractId::Exp),
        LayerKind::Map => ContractSet::of(ContractId::Map),
        LayerKind::Presentation => {
            ContractSet::of(ContractId::Pres).union(ContractSet::of(ContractId::Intent))
        }
        LayerKind::Output => ContractSet::of(ContractId::Output),
    }
}

/// Allowed envelope-family (consume, produce) pairs for a layer kind (ADR-0039 §3.2).
#[must_use]
pub const fn allowed_envelope_families(kind: LayerKind) -> (FamilySet, FamilySet) {
    match kind {
        LayerKind::Source => (
            FamilySet::EMPTY,
            FamilySet::of(EnvelopeFamily::Fact).with_family(EnvelopeFamily::Intent),
        ),
        LayerKind::Ingestion => (
            FamilySet::of(EnvelopeFamily::Fact).with_family(EnvelopeFamily::Intent),
            FamilySet::of(EnvelopeFamily::Fact).with_family(EnvelopeFamily::Intent),
        ),
        LayerKind::Snapshot => (FamilySet::of(EnvelopeFamily::Fact), FamilySet::EMPTY),
        LayerKind::Content | LayerKind::Field | LayerKind::Map => {
            (FamilySet::EMPTY, FamilySet::EMPTY)
        }
        LayerKind::Experience => (FamilySet::of(EnvelopeFamily::Feedback), FamilySet::EMPTY),
        LayerKind::Presentation => (
            FamilySet::of(EnvelopeFamily::Intent),
            FamilySet::of(EnvelopeFamily::Intent)
                .with_family(EnvelopeFamily::Output)
                .with_family(EnvelopeFamily::Feedback),
        ),
        LayerKind::Output => (FamilySet::of(EnvelopeFamily::Output), FamilySet::EMPTY),
    }
}

/// Fallback used when a layer fails, times out or is revoked.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    LastReadyGeneration,
    BaselineOrder,
    Heuristic,
    StructuralFallback,
    Unavailable,
    DisableForSession,
}

impl Fallback {
    pub const ALL: [Fallback; 6] = [
        Fallback::LastReadyGeneration,
        Fallback::BaselineOrder,
        Fallback::Heuristic,
        Fallback::StructuralFallback,
        Fallback::Unavailable,
        Fallback::DisableForSession,
    ];
}

/// Fault-isolation policy of a layer worker (ADR-0039 §3.4 failure-mode table).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultPolicy {
    pub on_timeout: Fallback,
    pub on_panic: Fallback,
    pub on_error: Fallback,
    pub on_revoke: Fallback,
    pub restart_backoff_ms: u32,
    pub max_restarts: u8,
}

impl FaultPolicy {
    /// Default policy per layer kind.
    #[must_use]
    pub const fn for_kind(kind: LayerKind) -> Self {
        match kind {
            LayerKind::Content => Self {
                on_timeout: Fallback::LastReadyGeneration,
                on_panic: Fallback::LastReadyGeneration,
                on_error: Fallback::Unavailable,
                on_revoke: Fallback::Unavailable,
                restart_backoff_ms: 500,
                max_restarts: 3,
            },
            LayerKind::Experience => Self {
                on_timeout: Fallback::BaselineOrder,
                on_panic: Fallback::BaselineOrder,
                on_error: Fallback::BaselineOrder,
                on_revoke: Fallback::BaselineOrder,
                restart_backoff_ms: 500,
                max_restarts: 3,
            },
            LayerKind::Map => Self {
                on_timeout: Fallback::StructuralFallback,
                on_panic: Fallback::StructuralFallback,
                on_error: Fallback::Unavailable,
                on_revoke: Fallback::Unavailable,
                restart_backoff_ms: 500,
                max_restarts: 3,
            },
            LayerKind::Source
            | LayerKind::Ingestion
            | LayerKind::Snapshot
            | LayerKind::Field
            | LayerKind::Presentation
            | LayerKind::Output => Self {
                on_timeout: Fallback::LastReadyGeneration,
                on_panic: Fallback::Unavailable,
                on_error: Fallback::Unavailable,
                on_revoke: Fallback::Unavailable,
                restart_backoff_ms: 500,
                max_restarts: 3,
            },
        }
    }

    /// Validate backoff and restart bounds.
    ///
    /// # Errors
    /// Returns [`LayerError::Range`] / [`LayerError::OutOfBounds`].
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.restart_backoff_ms < MIN_RESTART_BACKOFF_MS
            || self.restart_backoff_ms > MAX_RESTART_BACKOFF_MS
        {
            return Err(LayerError::Range {
                field: "fault.restart_backoff_ms",
                value: u64::from(self.restart_backoff_ms),
                min: u64::from(MIN_RESTART_BACKOFF_MS),
                max: u64::from(MAX_RESTART_BACKOFF_MS),
            });
        }
        if self.max_restarts > MAX_RESTARTS {
            return Err(LayerError::OutOfBounds {
                field: "fault.max_restarts",
                value: u64::from(self.max_restarts),
                max: u64::from(MAX_RESTARTS),
            });
        }
        Ok(())
    }
}

/// Bounded-queue / coalescing policy (ADR-0039 §3.4 backpressure rules).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "policy", rename_all = "snake_case")]
pub enum Backpressure {
    /// Queue 1 latest-wins per `(scope, revision)`.
    LatestWins { capacity: u16 },
    /// Bounded FIFO queue.
    BoundedQueue { capacity: u16 },
    /// Bounded ring dropping the oldest and folding it into a dropped counter.
    DropOldestFolded { capacity: u16 },
}

impl Backpressure {
    /// Latest-wins capacity-1 policy.
    #[must_use]
    pub const fn latest_wins() -> Self {
        Backpressure::LatestWins { capacity: 1 }
    }

    /// Bounded queue policy.
    #[must_use]
    pub const fn bounded(capacity: u16) -> Self {
        Backpressure::BoundedQueue { capacity }
    }

    /// Drop-oldest folded policy.
    #[must_use]
    pub const fn drop_oldest_folded(capacity: u16) -> Self {
        Backpressure::DropOldestFolded { capacity }
    }

    /// Queue capacity.
    #[must_use]
    pub const fn capacity(self) -> u16 {
        match self {
            Backpressure::LatestWins { capacity }
            | Backpressure::BoundedQueue { capacity }
            | Backpressure::DropOldestFolded { capacity } => capacity,
        }
    }

    /// Validate the capacity rules.
    ///
    /// # Errors
    /// Returns [`LayerError::Range`] for an invalid capacity.
    pub fn validate(self) -> Result<(), LayerError> {
        let capacity = self.capacity();
        match self {
            Backpressure::LatestWins { .. } if capacity == 1 => Ok(()),
            Backpressure::LatestWins { .. } => Err(LayerError::Range {
                field: "backpressure.capacity",
                value: u64::from(capacity),
                min: 1,
                max: 1,
            }),
            Backpressure::BoundedQueue { .. } | Backpressure::DropOldestFolded { .. } => {
                if (1..=MAX_QUEUE_DEPTH).contains(&capacity) {
                    Ok(())
                } else {
                    Err(LayerError::Range {
                        field: "backpressure.capacity",
                        value: u64::from(capacity),
                        min: 1,
                        max: u64::from(MAX_QUEUE_DEPTH),
                    })
                }
            }
        }
    }
}

/// Where a layer executes; optional layers may never run on the key→speech path (LC-4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPath {
    KeyToSpeech,
    ReaderLane,
    ExplicitCommand,
    BackgroundWorker,
}

impl ExecutionPath {
    /// True when the path is the hot key→speech path.
    #[must_use]
    pub const fn is_key_path(self) -> bool {
        matches!(self, ExecutionPath::KeyToSpeech)
    }
}

/// Cooperative cancellation token shared by a layer worker and its owner.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    /// Fresh, not cancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation; idempotent and visible to every clone.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// True once cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Check the token at `processed` items with the given validated stride.
    #[must_use]
    pub fn check_at(&self, processed: usize, stride: u16) -> bool {
        stride != 0 && processed.is_multiple_of(usize::from(stride)) && self.is_cancelled()
    }
}

/// Scope/revision/epoch/generation tag for requests and replies; stale replies are dropped.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestTag {
    pub scope: HashedScopeKey,
    pub revision: u64,
    pub epoch: u64,
    pub generation: u64,
}

impl RequestTag {
    /// True when a reply with `self` is stale against `current` (different scope/epoch or an
    /// older revision/generation).
    #[must_use]
    pub const fn is_stale_against(&self, current: &RequestTag) -> bool {
        self.scope.0 != current.scope.0
            || self.epoch != current.epoch
            || self.revision < current.revision
            || self.generation < current.generation
    }
}

/// Result of one layer call. Stale-carrying variants keep the tag so the owner can drop them
/// deterministically.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LayerOutcome<T> {
    Ready {
        generation: u64,
        value: T,
    },
    Degraded {
        reason: crate::layer::DegradeCode,
        serving: Option<T>,
    },
    Stale {
        tag: RequestTag,
    },
    TimedOut,
    Cancelled,
    Unavailable {
        reason: crate::layer::DegradeCode,
    },
}

/// Full pipeline contract spec of one layer: descriptor, I/O, envelope grants, fault policy,
/// backpressure and execution path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayerContractSpec {
    pub descriptor: LayerDescriptor,
    pub io: LayerIo,
    pub fault: FaultPolicy,
    pub backpressure: Backpressure,
    pub execution: ExecutionPath,
    pub cancel_stride: u16,
}

impl LayerContractSpec {
    /// Validate descriptor, declared contracts/envelopes, fault policy, backpressure, execution
    /// path and cancellation stride.
    ///
    /// # Errors
    /// Returns the first validation error.
    pub fn validate(&self) -> Result<(), LayerError> {
        self.descriptor.validate()?;
        self.io.validate()?;
        let layer = self.descriptor.id.to_string();
        let kind = self.descriptor.kind;
        let allowed_in = allowed_inputs(kind);
        let allowed_out = allowed_outputs(kind);
        let allowed_all = allowed_in.union(allowed_out);
        if !self.io.consumes.is_subset_of(allowed_in) {
            let contract = self
                .io
                .consumes
                .ids()
                .into_iter()
                .find(|c| !allowed_in.contains_id(*c))
                .unwrap_or(ContractId::Fact);
            return Err(LayerError::DisallowedContract {
                layer,
                what: "consume",
                contract,
            });
        }
        if !self.io.produces.is_subset_of(allowed_out) {
            let contract = self
                .io
                .produces
                .ids()
                .into_iter()
                .find(|c| !allowed_out.contains_id(*c))
                .unwrap_or(ContractId::Fact);
            return Err(LayerError::DisallowedContract {
                layer,
                what: "produce",
                contract,
            });
        }
        for contract in self
            .io
            .consumes
            .ids()
            .into_iter()
            .chain(self.io.produces.ids())
        {
            if !self
                .descriptor
                .contracts
                .iter()
                .any(|row| row.id == contract)
            {
                return Err(LayerError::UndeclaredContract { layer, contract });
            }
        }
        for row in &self.descriptor.contracts {
            if !allowed_all.contains_id(row.id) {
                return Err(LayerError::DisallowedContract {
                    layer,
                    what: "declare",
                    contract: row.id,
                });
            }
        }
        let (allowed_consume, allowed_produce) = allowed_envelope_families(kind);
        if !self.io.grants.consume.is_subset_of(allowed_consume) {
            let family = self
                .io
                .grants
                .consume
                .families()
                .into_iter()
                .find(|f| !allowed_consume.contains(*f))
                .unwrap_or(EnvelopeFamily::Fact);
            return Err(LayerError::DisallowedEnvelope {
                layer,
                what: "consume",
                family,
            });
        }
        if !self.io.grants.produce.is_subset_of(allowed_produce) {
            let family = self
                .io
                .grants
                .produce
                .families()
                .into_iter()
                .find(|f| !allowed_produce.contains(*f))
                .unwrap_or(EnvelopeFamily::Fact);
            return Err(LayerError::DisallowedEnvelope {
                layer,
                what: "produce",
                family,
            });
        }
        self.fault.validate()?;
        self.backpressure.validate()?;
        if kind.is_optional_advisory() && self.execution.is_key_path() {
            return Err(LayerError::Malformed {
                field: "layer.execution",
                detail: "optional layers may not run on the key-to-speech path",
            });
        }
        if !(MIN_CANCEL_STRIDE..=MAX_CANCEL_STRIDE).contains(&self.cancel_stride) {
            return Err(LayerError::Range {
                field: "layer.cancel_stride",
                value: u64::from(self.cancel_stride),
                min: u64::from(MIN_CANCEL_STRIDE),
                max: u64::from(MAX_CANCEL_STRIDE),
            });
        }
        Ok(())
    }

    /// Admit an inbound envelope: validate it, require the consume grant, and apply the
    /// fail-closed privacy gate for optional advisory layers.
    ///
    /// # Errors
    /// Returns a typed error; a non-eligible marker on an optional layer fails closed.
    pub fn admit_envelope(
        &self,
        envelope: &Envelope,
        allow_restricted: bool,
    ) -> Result<(), LayerError> {
        self.validate()?;
        envelope.validate()?;
        let family = envelope.family();
        if !self.io.grants.consume.contains(family) {
            return Err(LayerError::EnvelopeNotGranted {
                layer: self.descriptor.id.to_string(),
                what: "consume",
                family,
            });
        }
        optional_privacy_gate(self.descriptor.kind, envelope.privacy(), allow_restricted)?;
        Ok(())
    }

    /// Check that this layer may emit the envelope: validate it and require the produce grant.
    /// Feedback is only emitted by L6 and is always `Normal`-marked.
    ///
    /// # Errors
    /// Returns a typed error when the envelope is malformed or not granted.
    pub fn emit_envelope(&self, envelope: &Envelope) -> Result<(), LayerError> {
        self.validate()?;
        envelope.validate()?;
        let family = envelope.family();
        if !self.io.grants.produce.contains(family) {
            return Err(LayerError::EnvelopeNotGranted {
                layer: self.descriptor.id.to_string(),
                what: "produce",
                family,
            });
        }
        if family == EnvelopeFamily::Feedback && self.descriptor.kind != LayerKind::Presentation {
            return Err(LayerError::DisallowedEnvelope {
                layer: self.descriptor.id.to_string(),
                what: "produce",
                family,
            });
        }
        Ok(())
    }

    /// Whether the layer declares the given privacy class as its data classification.
    #[must_use]
    pub fn privacy_class(&self) -> Option<crate::privacy::PrivacyClass> {
        self.descriptor.privacy
    }
}

/// Pure contract interface implemented by every layer (the runtime worker drives it; this
/// crate stays tokio-free).
pub trait LayerContract {
    /// The declared descriptor and pipeline contract.
    fn spec(&self) -> &LayerContractSpec;
}

/// Fail-closed privacy gate for an optional advisory layer (LC-5): only `Normal` (or
/// `Restricted` with an explicit grant) may enter; every other marker is rejected, never
/// silently stripped.
///
/// # Errors
/// Returns [`LayerError::PrivacyExcluded`].
pub fn optional_privacy_gate(
    kind: LayerKind,
    mark: PrivacyMark,
    allow_restricted: bool,
) -> Result<(), LayerError> {
    if kind.is_optional_advisory() {
        mark.optional_eligibility(allow_restricted)
            .map_err(LayerError::PrivacyExcluded)?;
    }
    Ok(())
}

/// Whether a privacy marker is allowed as an envelope payload of an optional layer.
#[must_use]
pub const fn optional_layer_may_see(mark: PrivacyMark, allow_restricted: bool) -> bool {
    mark.can_enter_optional_layer(allow_restricted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounds::ENVELOPE_SCHEMA_VERSION;
    use crate::envelope::{
        FactBody, FactChange, FactEnvelope, FactValueWire, Origin, OriginChannel, OutputBody,
        OutputEnvelope, Provenance,
    };
    use crate::layer::{Capabilities, LayerBudgets, LayerId};
    use crate::privacy::HashedScopeKey;
    use crate::version::{
        CONTENT_V1, EXP_V1, FACT_V1, FIELD_V1, GRAPH_V1, INTENT_V1, MAP_V1, OUTPUT_V1, PRES_V1,
        WEIGHTS_V1,
    };

    fn lid(id: &'static str) -> LayerId {
        LayerId::new(id).unwrap()
    }

    fn content_spec() -> LayerContractSpec {
        LayerContractSpec {
            descriptor: LayerDescriptor {
                id: lid("content.views.hash"),
                kind: LayerKind::Content,
                impl_version: (1, 0),
                contracts: vec![GRAPH_V1, CONTENT_V1, WEIGHTS_V1],
                capabilities: Capabilities::ALL,
                privacy: Some(crate::privacy::PrivacyClass::Secret),
                replaceable: true,
                budgets: LayerBudgets::content(),
            },
            io: LayerIo {
                consumes: ContractSet::from_ids(&[ContractId::Graph, ContractId::Weights]),
                produces: ContractSet::of(ContractId::Content),
                grants: EnvelopeGrants::default(),
            },
            fault: FaultPolicy::for_kind(LayerKind::Content),
            backpressure: Backpressure::bounded(16),
            execution: ExecutionPath::ExplicitCommand,
            cancel_stride: 128,
        }
    }

    fn experience_spec() -> LayerContractSpec {
        LayerContractSpec {
            descriptor: LayerDescriptor {
                id: lid("experience.heuristics"),
                kind: LayerKind::Experience,
                impl_version: (1, 0),
                contracts: vec![GRAPH_V1, EXP_V1],
                capabilities: Capabilities::ALL,
                privacy: Some(crate::privacy::PrivacyClass::Secret),
                replaceable: true,
                budgets: LayerBudgets::experience_heuristics(),
            },
            io: LayerIo {
                consumes: ContractSet::from_ids(&[ContractId::Graph, ContractId::Exp]),
                produces: ContractSet::of(ContractId::Exp),
                grants: EnvelopeGrants {
                    consume: FamilySet::of(EnvelopeFamily::Feedback),
                    produce: FamilySet::EMPTY,
                },
            },
            fault: FaultPolicy::for_kind(LayerKind::Experience),
            backpressure: Backpressure::latest_wins(),
            execution: ExecutionPath::ExplicitCommand,
            cancel_stride: 128,
        }
    }

    fn fact() -> FactEnvelope {
        FactEnvelope {
            version: ENVELOPE_SCHEMA_VERSION,
            contract: FACT_V1,
            origin: Origin {
                channel: OriginChannel::Connector,
                slot: 1,
                generation: 1,
                scope: Some(HashedScopeKey(9)),
            },
            source_class: crate::codes::SourceClass::Primary,
            provenance: Provenance {
                trust: crate::codes::TrustTier::T0Core,
                seq: 1,
                basis: crate::envelope::Basis::None,
            },
            privacy: PrivacyMark::Normal,
            body: FactBody {
                change: FactChange::Assert,
                group: 1,
                value: Some(FactValueWire::Text {
                    text: "label".to_owned(),
                }),
                confidence_milli: Some(1000),
                ttl_ms: None,
            },
        }
    }

    fn output() -> OutputEnvelope {
        OutputEnvelope {
            version: ENVELOPE_SCHEMA_VERSION,
            contract: OUTPUT_V1,
            origin: Origin {
                channel: OriginChannel::Presentation,
                slot: 0,
                generation: 0,
                scope: None,
            },
            provenance: Provenance {
                trust: crate::codes::TrustTier::T0Core,
                seq: 1,
                basis: crate::envelope::Basis::None,
            },
            privacy: PrivacyMark::Normal,
            body: OutputBody::Cue { cue: 3 },
        }
    }

    #[test]
    fn contract_and_family_sets_are_deterministic_and_bounded() {
        let all_contracts = ContractSet::from_ids(&ContractId::ALL);
        assert_eq!(all_contracts, ContractSet::ALL);
        assert_eq!(all_contracts.ids(), ContractId::ALL.to_vec());
        assert_eq!(ContractSet::ALL.validate(), Ok(()));
        assert!(ContractSet(1 << 11).validate().is_err());
        let fams = FamilySet::from_families(&EnvelopeFamily::ALL);
        assert_eq!(fams, FamilySet::ALL);
        assert_eq!(fams.families(), EnvelopeFamily::ALL.to_vec());
        assert_eq!(FamilySet::ALL.validate(), Ok(()));
        assert!(FamilySet(0x10).validate().is_err());
        let mut set = ContractSet::EMPTY;
        set = set.with_id(ContractId::Map);
        assert!(set.contains_id(ContractId::Map));
        assert!(!set.contains_id(ContractId::Fact));
        assert!(set.is_subset_of(ContractSet::ALL));
    }

    #[test]
    fn kind_allowlists_are_disjoint_where_required() {
        for kind in LayerKind::ALL {
            let inputs = allowed_inputs(kind);
            let outputs = allowed_outputs(kind);
            inputs.validate().unwrap();
            outputs.validate().unwrap();
            let (consume, produce) = allowed_envelope_families(kind);
            consume.validate().unwrap();
            produce.validate().unwrap();
            if matches!(
                kind,
                LayerKind::Content | LayerKind::Experience | LayerKind::Map
            ) {
                assert!(!produce.contains(EnvelopeFamily::Fact));
                assert!(!produce.contains(EnvelopeFamily::Feedback));
            }
            if kind == LayerKind::Experience {
                assert_eq!(consume, FamilySet::of(EnvelopeFamily::Feedback));
            }
        }
    }

    #[test]
    fn valid_specs_validate_and_bad_io_is_rejected() {
        content_spec().validate().unwrap();
        experience_spec().validate().unwrap();

        let mut bad = content_spec();
        bad.io.produces = ContractSet::of(ContractId::Graph);
        assert!(matches!(
            bad.validate(),
            Err(LayerError::DisallowedContract { .. })
        ));

        let mut bad = content_spec();
        bad.io.consumes = ContractSet::of(ContractId::Fact);
        assert!(matches!(
            bad.validate(),
            Err(LayerError::DisallowedContract { .. })
        ));

        let mut bad = content_spec();
        bad.io.produces =
            ContractSet::of(ContractId::Content).union(ContractSet::of(ContractId::Map));
        assert!(matches!(
            bad.validate(),
            Err(LayerError::DisallowedContract { .. })
        ));

        let mut bad = content_spec();
        bad.io.consumes = ContractSet::of(ContractId::Map);
        assert!(matches!(
            bad.validate(),
            Err(LayerError::DisallowedContract { .. })
        ));

        let mut bad = content_spec();
        bad.descriptor.contracts = vec![GRAPH_V1];
        // The descriptor does not declare CONTENT_V1 which it produces.
        assert!(matches!(
            bad.validate(),
            Err(LayerError::UndeclaredContract { .. })
        ));

        let mut bad = experience_spec();
        bad.io.grants.produce = FamilySet::of(EnvelopeFamily::Feedback);
        assert!(matches!(
            bad.validate(),
            Err(LayerError::DisallowedEnvelope { .. })
        ));

        let mut bad = experience_spec();
        bad.io.grants.consume = FamilySet::of(EnvelopeFamily::Output);
        assert!(matches!(
            bad.validate(),
            Err(LayerError::DisallowedEnvelope { .. })
        ));
    }

    fn map_spec() -> LayerContractSpec {
        LayerContractSpec {
            descriptor: LayerDescriptor {
                id: lid("map.content"),
                kind: LayerKind::Map,
                impl_version: (1, 0),
                contracts: vec![GRAPH_V1, MAP_V1],
                capabilities: Capabilities::ALL,
                privacy: Some(crate::privacy::PrivacyClass::Secret),
                replaceable: true,
                budgets: LayerBudgets::content_map(),
            },
            io: LayerIo {
                consumes: ContractSet::of(ContractId::Graph),
                produces: ContractSet::of(ContractId::Map),
                grants: EnvelopeGrants::default(),
            },
            fault: FaultPolicy::for_kind(LayerKind::Map),
            backpressure: Backpressure::latest_wins(),
            execution: ExecutionPath::ExplicitCommand,
            cancel_stride: 128,
        }
    }

    #[test]
    fn optional_layers_cannot_run_on_the_key_path_and_stride_is_bounded() {
        for mut spec in [content_spec(), experience_spec(), map_spec()] {
            spec.execution = ExecutionPath::KeyToSpeech;
            assert!(matches!(spec.validate(), Err(LayerError::Malformed { .. })));
            spec.execution = ExecutionPath::ExplicitCommand;
            spec.validate().unwrap();
        }
        let mut bad = content_spec();
        bad.cancel_stride = MIN_CANCEL_STRIDE - 1;
        assert!(matches!(bad.validate(), Err(LayerError::Range { .. })));
        bad.cancel_stride = MAX_CANCEL_STRIDE + 1;
        assert!(matches!(bad.validate(), Err(LayerError::Range { .. })));
        bad.cancel_stride = MAX_CANCEL_STRIDE;
        bad.validate().unwrap();
    }

    #[test]
    fn fault_policies_backpressure_and_fallback_validate() {
        for kind in LayerKind::ALL {
            let policy = FaultPolicy::for_kind(kind);
            policy.validate().unwrap();
            assert_eq!(policy.restart_backoff_ms, 500);
        }
        assert_eq!(
            FaultPolicy::for_kind(LayerKind::Experience).on_panic,
            Fallback::BaselineOrder
        );
        assert_eq!(
            FaultPolicy::for_kind(LayerKind::Map).on_timeout,
            Fallback::StructuralFallback
        );
        assert_eq!(
            FaultPolicy::for_kind(LayerKind::Content).on_error,
            Fallback::Unavailable
        );
        let mut bad = FaultPolicy::for_kind(LayerKind::Content);
        bad.restart_backoff_ms = MIN_RESTART_BACKOFF_MS - 1;
        assert!(bad.validate().is_err());
        bad.restart_backoff_ms = MAX_RESTART_BACKOFF_MS + 1;
        assert!(bad.validate().is_err());
        bad.restart_backoff_ms = 500;
        bad.max_restarts = MAX_RESTARTS + 1;
        assert!(bad.validate().is_err());
        for bp in [
            Backpressure::latest_wins(),
            Backpressure::bounded(16),
            Backpressure::drop_oldest_folded(4),
        ] {
            bp.validate().unwrap();
            let json = serde_json::to_string(&bp).unwrap();
            assert_eq!(serde_json::from_str::<Backpressure>(&json).unwrap(), bp);
        }
        assert!(Backpressure::LatestWins { capacity: 2 }.validate().is_err());
        assert!(
            Backpressure::BoundedQueue { capacity: 0 }
                .validate()
                .is_err()
        );
        assert!(
            Backpressure::BoundedQueue {
                capacity: MAX_QUEUE_DEPTH + 1
            }
            .validate()
            .is_err()
        );
        for fb in Fallback::ALL {
            let json = serde_json::to_string(&fb).unwrap();
            assert_eq!(serde_json::from_str::<Fallback>(&json).unwrap(), fb);
        }
        for path in [
            ExecutionPath::KeyToSpeech,
            ExecutionPath::ReaderLane,
            ExecutionPath::ExplicitCommand,
            ExecutionPath::BackgroundWorker,
        ] {
            assert_eq!(path.is_key_path(), path == ExecutionPath::KeyToSpeech);
            let json = serde_json::to_string(&path).unwrap();
            assert_eq!(serde_json::from_str::<ExecutionPath>(&json).unwrap(), path);
        }
    }

    #[test]
    fn cancellation_and_stale_tagging() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(clone.is_cancelled());
        assert!(clone.check_at(128, 128));
        assert!(!clone.check_at(127, 128));
        assert!(!token.check_at(128, 0));

        let current = RequestTag {
            scope: HashedScopeKey(1),
            revision: 2,
            epoch: 3,
            generation: 4,
        };
        let mut stale = current;
        stale.revision = 1;
        assert!(stale.is_stale_against(&current));
        let mut stale = current;
        stale.epoch = 2;
        assert!(stale.is_stale_against(&current));
        let mut stale = current;
        stale.scope = HashedScopeKey(2);
        assert!(stale.is_stale_against(&current));
        assert!(!current.is_stale_against(&current));
        let newer = RequestTag {
            generation: 5,
            ..current
        };
        assert!(!newer.is_stale_against(&current));
        let json = serde_json::to_string(&current).unwrap();
        assert_eq!(serde_json::from_str::<RequestTag>(&json).unwrap(), current);
        assert!(
            serde_json::from_str::<RequestTag>(
                r#"{"scope":1,"revision":2,"epoch":3,"generation":4,"x":1}"#
            )
            .is_err()
        );

        let outcome: LayerOutcome<u32> = LayerOutcome::Ready {
            generation: 1,
            value: 7,
        };
        assert_eq!(outcome.clone(), outcome);
        assert!(matches!(
            LayerOutcome::<u32>::Stale { tag: current },
            LayerOutcome::Stale { .. }
        ));
    }

    #[test]
    fn envelope_grants_and_privacy_gate_on_admission() {
        let spec = experience_spec();
        let fb = Envelope::Fact(fact());
        assert!(matches!(
            spec.admit_envelope(&fb, false),
            Err(LayerError::EnvelopeNotGranted { .. })
        ));
        let secret = Envelope::Fact(fact());
        let content = content_spec();
        assert!(matches!(
            content.admit_envelope(&secret, false),
            Err(LayerError::EnvelopeNotGranted { .. })
        ));

        // A presentation layer can emit output intent but not a fact.
        let mut pres = content_spec();
        pres.descriptor.id = lid("presentation.chooser");
        pres.descriptor.kind = LayerKind::Presentation;
        pres.descriptor.contracts = vec![
            INTENT_V1, GRAPH_V1, CONTENT_V1, FIELD_V1, EXP_V1, MAP_V1, PRES_V1,
        ];
        pres.io.consumes = ContractSet::from_ids(&[
            ContractId::Graph,
            ContractId::Content,
            ContractId::Field,
            ContractId::Exp,
            ContractId::Map,
        ]);
        pres.io.produces = ContractSet::from_ids(&[ContractId::Pres, ContractId::Intent]);
        pres.io.grants = EnvelopeGrants {
            consume: FamilySet::of(EnvelopeFamily::Intent),
            produce: FamilySet::of(EnvelopeFamily::Intent)
                .with_family(EnvelopeFamily::Output)
                .with_family(EnvelopeFamily::Feedback),
        };
        pres.fault = FaultPolicy::for_kind(LayerKind::Presentation);
        pres.validate().unwrap();
        pres.emit_envelope(&Envelope::Output(output())).unwrap();
        assert!(matches!(
            pres.emit_envelope(&Envelope::Fact(fact())),
            Err(LayerError::EnvelopeNotGranted { .. })
        ));

        // Optional layer privacy gate: sensitive facts never enter L3/L5/L5b.
        for kind in [LayerKind::Content, LayerKind::Experience, LayerKind::Map] {
            assert!(optional_privacy_gate(kind, PrivacyMark::Normal, false).is_ok());
            assert!(matches!(
                optional_privacy_gate(kind, PrivacyMark::Secret, true),
                Err(LayerError::PrivacyExcluded(_))
            ));
            assert!(matches!(
                optional_privacy_gate(kind, PrivacyMark::Restricted, false),
                Err(LayerError::PrivacyExcluded(_))
            ));
            assert!(optional_privacy_gate(kind, PrivacyMark::Restricted, true).is_ok());
        }
        assert!(optional_privacy_gate(LayerKind::Source, PrivacyMark::Secret, false).is_ok());
        assert!(optional_layer_may_see(PrivacyMark::Normal, false));
        assert!(!optional_layer_may_see(PrivacyMark::Secret, true));
    }

    #[test]
    fn spec_json_roundtrip_of_io_and_policy() {
        let spec = content_spec();
        let io_json = serde_json::to_string(&spec.io).unwrap();
        assert_eq!(serde_json::from_str::<LayerIo>(&io_json).unwrap(), spec.io);
        let fault_json = serde_json::to_string(&spec.fault).unwrap();
        assert_eq!(
            serde_json::from_str::<FaultPolicy>(&fault_json).unwrap(),
            spec.fault
        );
        let bad = r#"{"consume":1,"produce":0,"grants":{"consume":0,"produce":0,"extra":1}}"#;
        assert!(serde_json::from_str::<LayerIo>(bad).is_err());
    }
}
