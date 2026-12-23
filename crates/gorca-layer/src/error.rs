// SPDX-License-Identifier: GPL-3.0-or-later
//! Fail-closed error type of the layer contracts.
//!
//! Library errors use `thiserror` and never panic across a contract boundary; malformed input
//! is rejected with a typed error instead of being guessed or truncated.

use thiserror::Error;

use crate::dag::DagViolation;
use crate::envelope::EnvelopeFamily;
use crate::layer::{LayerEvent, LayerState};
use crate::privacy::{PrivacyExclusion, PrivacyMark};
use crate::truth::TruthViolation;
use crate::version::ContractId;

/// Any contract, validation or state-transition failure.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum LayerError {
    #[error("unsupported schema version {found}, expected {expected}")]
    UnsupportedVersion { found: u64, expected: u64 },
    #[error("unsupported contract version {version:?} for contract {id:?}")]
    UnknownContractVersion { id: ContractId, version: String },
    #[error("contract mismatch: expected {expected}, found {found}")]
    ContractMismatch { expected: String, found: String },
    #[error("malformed {field}: {detail}")]
    Malformed {
        field: &'static str,
        detail: &'static str,
    },
    #[error("{field} out of bounds: {value} (max {max})")]
    OutOfBounds {
        field: &'static str,
        value: u64,
        max: u64,
    },
    #[error("{field} below minimum: {value} (min {min})")]
    BelowMinimum {
        field: &'static str,
        value: u64,
        min: u64,
    },
    #[error("{field} out of range: {value} not in {min}..={max}")]
    Range {
        field: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
    #[error("privacy exclusion: {0:?}")]
    PrivacyExcluded(PrivacyExclusion),
    #[error("privacy marker downgrade from {from:?} to {to:?} is not allowed")]
    PrivacyDowngrade { from: PrivacyMark, to: PrivacyMark },
    #[error("privacy marker {0:?} is not eligible for this envelope")]
    PrivacyNotEligible(PrivacyMark),
    #[error("invalid augmentation: {0}")]
    InvalidAugmentation(&'static str),
    #[error("append-only violation: {0}")]
    AppendOnlyViolation(&'static str),
    #[error("invalid layer state transition from {from:?} on {event:?}")]
    InvalidTransition { from: LayerState, event: LayerEvent },
    #[error("layer DAG violation: {0:?}")]
    Dag(DagViolation),
    #[error("truth separation violation: {0:?}")]
    Truth(TruthViolation),
    #[error("duplicate layer id {0}")]
    DuplicateLayer(String),
    #[error("unknown layer id {0}")]
    UnknownLayer(String),
    #[error("duplicate contract entry {0:?}")]
    DuplicateContract(ContractId),
    #[error("duplicate contract version {0}")]
    DuplicateContractVersion(String),
    #[error("contract table is not in canonical sorted order")]
    Unsorted,
    #[error("layer {layer} contract {contract:?} is not declared in its descriptor")]
    UndeclaredContract { layer: String, contract: ContractId },
    #[error("layer {layer} may not declare {what} contract {contract:?}")]
    DisallowedContract {
        layer: String,
        what: &'static str,
        contract: ContractId,
    },
    #[error("layer {layer} may not use envelope family {family:?} as {what}")]
    DisallowedEnvelope {
        layer: String,
        what: &'static str,
        family: EnvelopeFamily,
    },
    #[error("layer {layer} is not granted envelope family {family:?} as {what}")]
    EnvelopeNotGranted {
        layer: String,
        what: &'static str,
        family: EnvelopeFamily,
    },
    #[error("invalid capability bits {0:#x}")]
    InvalidCapabilities(u32),
    #[error("layer {layer} implementations differ in contracts: {detail}")]
    ContractSwapMismatch { layer: String, detail: &'static str },
    #[error("invalid magic bytes")]
    InvalidMagic,
    #[error("invalid endpoint kind for {role}")]
    InvalidEndpoint {
        role: &'static str,
        kind: &'static str,
    },
    #[error("envelope family mismatch: expected {expected:?}, found {found:?}")]
    EnvelopeFamilyMismatch {
        expected: EnvelopeFamily,
        found: EnvelopeFamily,
    },
    #[error("experience event rejected: {0}")]
    ExpEventRejected(&'static str),
    #[error("checkpoint metadata invalid: {0}")]
    CheckpointInvalid(&'static str),
}
