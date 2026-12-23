// SPDX-License-Identifier: GPL-3.0-or-later
//! The four typed pipeline envelopes: Fact, Intent, Feedback and Output (ADR-0039 §3.2).
//!
//! Every envelope carries an explicit schema version, a registry-validated contract version,
//! an origin, provenance, a mandatory privacy marker and bounded fields. Deserialisation
//! rejects unknown fields, wrong versions, contract mismatches, out-of-bound values and
//! invalid privacy markers before the value exists; [`validate`](Envelope::validate) repeats
//! the checks for direct construction.

use serde::{Deserialize, Serialize};

use crate::augmentation::{AugmentationClass, augmentation_group_by_code};
use crate::bounds::{
    ENVELOPE_SCHEMA_VERSION, EVIDENCE_BIT, MAX_ANNOTATION_BYTES, MAX_BRAILLE_CELLS,
    MAX_DEADLINE_MS, MAX_FACT_TEXT_BYTES, MAX_FACT_TTL_MS, MAX_OUTPUT_UTTERANCES,
};
use crate::codes::{SourceClass, TrustTier};
use crate::error::LayerError;
use crate::experience::ExpEvent;
use crate::experience::require_feedback_privacy;
use crate::privacy::{HashedScopeKey, PrivacyMark};
use crate::version::{ContractVersion, EXP_V1, FACT_V1, INTENT_V1, OUTPUT_V1};

/// Envelope family; each layer declares which families it consumes and produces.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeFamily {
    Fact,
    Intent,
    Feedback,
    Output,
}

impl EnvelopeFamily {
    /// Every family in bit order.
    pub const ALL: [EnvelopeFamily; 4] = [
        EnvelopeFamily::Fact,
        EnvelopeFamily::Intent,
        EnvelopeFamily::Feedback,
        EnvelopeFamily::Output,
    ];

    /// Stable name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            EnvelopeFamily::Fact => "fact",
            EnvelopeFamily::Intent => "intent",
            EnvelopeFamily::Feedback => "feedback",
            EnvelopeFamily::Output => "output",
        }
    }

    /// Bit position in `FamilySet`.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            EnvelopeFamily::Fact => 0,
            EnvelopeFamily::Intent => 1,
            EnvelopeFamily::Feedback => 2,
            EnvelopeFamily::Output => 3,
        }
    }
}

/// Where an envelope came from. No raw transport or connector type is named.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginChannel {
    Connector,
    DocumentSource,
    BrowserAddon,
    Plugin,
    Input,
    BrailleInput,
    PointerInput,
    Command,
    Map,
    Presentation,
    Core,
    OutputBackend,
}

impl OriginChannel {
    pub const ALL: [OriginChannel; 12] = [
        OriginChannel::Connector,
        OriginChannel::DocumentSource,
        OriginChannel::BrowserAddon,
        OriginChannel::Plugin,
        OriginChannel::Input,
        OriginChannel::BrailleInput,
        OriginChannel::PointerInput,
        OriginChannel::Command,
        OriginChannel::Map,
        OriginChannel::Presentation,
        OriginChannel::Core,
        OriginChannel::OutputBackend,
    ];
}

/// Origin of an envelope: channel plus the recycled source slot/generation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub channel: OriginChannel,
    pub slot: u32,
    pub generation: u32,
    /// Hashed scope tag when the envelope is scope-bound; never a raw scope string.
    pub scope: Option<HashedScopeKey>,
}

/// What a fact's freshness is judged against (ADR-0024 §2.4), as wire-friendly variants.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    None,
    VisRev(u32),
    DocRev(u64),
    Capture(u64),
    Snapshot(u64),
}

/// Envelope provenance shared by the non-fact families (and the trust/seq/basis of facts).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub trust: TrustTier,
    pub seq: u64,
    pub basis: Basis,
}

fn check_version(version: u16) -> Result<(), LayerError> {
    if version == ENVELOPE_SCHEMA_VERSION {
        Ok(())
    } else {
        Err(LayerError::UnsupportedVersion {
            found: u64::from(version),
            expected: u64::from(ENVELOPE_SCHEMA_VERSION),
        })
    }
}

fn check_contract(found: &ContractVersion, expected: &ContractVersion) -> Result<(), LayerError> {
    found.validate()?;
    if found == expected {
        Ok(())
    } else {
        Err(LayerError::ContractMismatch {
            expected: expected.to_string(),
            found: found.to_string(),
        })
    }
}

fn check_channel(
    origin: &Origin,
    allowed: &[OriginChannel],
    detail: &'static str,
) -> Result<(), LayerError> {
    if allowed.contains(&origin.channel) {
        Ok(())
    } else {
        Err(LayerError::Malformed {
            field: "origin.channel",
            detail,
        })
    }
}

/// Change carried by a fact envelope.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactChange {
    Assert,
    Absent,
    Retract,
}

/// Wire shape of a fact value (validated against the group class; the ADR-0024 model keeps the
/// full `PropValue` contract).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum FactValueWire {
    Text {
        text: String,
    },
    Flag {
        value: bool,
    },
    Number {
        value: i64,
    },
    Code {
        code: u16,
    },
    Triple {
        parts: [u16; 3],
    },
    Rect {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}

impl FactValueWire {
    fn validate(&self, group: u16) -> Result<(), LayerError> {
        if let Some(aug) = augmentation_group_by_code(group) {
            match aug.class() {
                AugmentationClass::Evidence => match self {
                    FactValueWire::Triple { parts } => {
                        if parts[1] > 1000 || parts[2] > 1000 {
                            return Err(LayerError::OutOfBounds {
                                field: "fact.value.nav_hint",
                                value: u64::from(parts[2].max(parts[1])),
                                max: 1000,
                            });
                        }
                        Ok(())
                    }
                    _ => Err(LayerError::Malformed {
                        field: "fact.value",
                        detail: "nav-hint group requires a triple value",
                    }),
                },
                AugmentationClass::Annotation => match self {
                    FactValueWire::Text { text } => {
                        if text.is_empty() || text.len() > MAX_ANNOTATION_BYTES {
                            return Err(LayerError::OutOfBounds {
                                field: "fact.value.text",
                                value: text.len() as u64,
                                max: MAX_ANNOTATION_BYTES as u64,
                            });
                        }
                        Ok(())
                    }
                    _ => Err(LayerError::Malformed {
                        field: "fact.value",
                        detail: "annotation group requires a text value",
                    }),
                },
            }
        } else {
            match gorca_model::sem::GroupCode(group).classify() {
                gorca_model::sem::GroupClass::Semantic(_) => match self {
                    FactValueWire::Text { text } => {
                        if text.len() > MAX_FACT_TEXT_BYTES {
                            return Err(LayerError::OutOfBounds {
                                field: "fact.value.text",
                                value: text.len() as u64,
                                max: MAX_FACT_TEXT_BYTES as u64,
                            });
                        }
                        Ok(())
                    }
                    FactValueWire::Flag { .. }
                    | FactValueWire::Number { .. }
                    | FactValueWire::Code { .. } => Ok(()),
                    FactValueWire::Triple { .. } | FactValueWire::Rect { .. } => {
                        Err(LayerError::Malformed {
                            field: "fact.value",
                            detail: "evidence-shaped value on a semantic group",
                        })
                    }
                },
                gorca_model::sem::GroupClass::Evidence(kind) => {
                    use gorca_model::sem::EvidenceKind;
                    let ok = match kind {
                        EvidenceKind::HintIconClass
                        | EvidenceKind::HintSrcName
                        | EvidenceKind::HintTitleAttr
                        | EvidenceKind::VisualOcrText
                        | EvidenceKind::VisualLabelGuess => {
                            matches!(self, FactValueWire::Text { text } if text.len() <= MAX_FACT_TEXT_BYTES)
                        }
                        EvidenceKind::LayoutBox => matches!(self, FactValueWire::Rect { .. }),
                        EvidenceKind::LayoutCssHidden => matches!(self, FactValueWire::Flag { .. }),
                        EvidenceKind::NavQuicknavHint | EvidenceKind::NavLandmarkHint => {
                            matches!(
                                self,
                                FactValueWire::Triple { parts }
                                    if parts[1] <= 1000 && parts[2] <= 1000
                            )
                        }
                    };
                    if ok {
                        Ok(())
                    } else {
                        Err(LayerError::Malformed {
                            field: "fact.value",
                            detail: "value shape does not match the evidence kind",
                        })
                    }
                }
                gorca_model::sem::GroupClass::Unregistered(_) => Err(LayerError::Malformed {
                    field: "fact.group",
                    detail: "unregistered group code",
                }),
            }
        }
    }
}

/// Body of a fact envelope: group code, change and optional asserted value/confidence/TTL.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactBody {
    pub change: FactChange,
    pub group: u16,
    pub value: Option<FactValueWire>,
    pub confidence_milli: Option<u16>,
    pub ttl_ms: Option<u32>,
}

impl FactBody {
    fn validate(&self) -> Result<(), LayerError> {
        if augmentation_group_by_code(self.group).is_none() {
            match gorca_model::sem::GroupCode(self.group).classify() {
                gorca_model::sem::GroupClass::Semantic(group) if group.is_primary_only() => {
                    return Err(LayerError::Malformed {
                        field: "fact.group",
                        detail: "primary-only group cannot be asserted by a fact",
                    });
                }
                gorca_model::sem::GroupClass::Semantic(_)
                | gorca_model::sem::GroupClass::Evidence(_) => {}
                gorca_model::sem::GroupClass::Unregistered(_) => {
                    return Err(LayerError::Malformed {
                        field: "fact.group",
                        detail: "unregistered group code",
                    });
                }
            }
        }
        match self.change {
            FactChange::Assert => {
                let Some(value) = &self.value else {
                    return Err(LayerError::Malformed {
                        field: "fact.value",
                        detail: "assert requires a value",
                    });
                };
                let Some(confidence) = self.confidence_milli else {
                    return Err(LayerError::Malformed {
                        field: "fact.confidence_milli",
                        detail: "assert requires confidence",
                    });
                };
                if confidence > 1000 {
                    return Err(LayerError::OutOfBounds {
                        field: "fact.confidence_milli",
                        value: u64::from(confidence),
                        max: 1000,
                    });
                }
                if let Some(ttl) = self.ttl_ms
                    && (ttl == 0 || ttl > MAX_FACT_TTL_MS)
                {
                    return Err(LayerError::Range {
                        field: "fact.ttl_ms",
                        value: u64::from(ttl),
                        min: 1,
                        max: u64::from(MAX_FACT_TTL_MS),
                    });
                }
                value.validate(self.group)
            }
            FactChange::Absent | FactChange::Retract => {
                if self.value.is_some() || self.confidence_milli.is_some() || self.ttl_ms.is_some()
                {
                    return Err(LayerError::Malformed {
                        field: "fact.body",
                        detail: "absent/retract must not carry a value, confidence or TTL",
                    });
                }
                Ok(())
            }
        }
    }
}

/// Fact envelope (ADR-0024 fact contract, unchanged; envelope metadata added).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FactEnvelope {
    pub version: u16,
    pub contract: ContractVersion,
    pub origin: Origin,
    pub source_class: SourceClass,
    pub provenance: Provenance,
    pub privacy: PrivacyMark,
    pub body: FactBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFactEnvelope {
    version: u16,
    contract: ContractVersion,
    origin: Origin,
    source_class: SourceClass,
    provenance: Provenance,
    privacy: PrivacyMark,
    body: FactBody,
}

impl FactEnvelope {
    /// Validate version, contract, origin, provenance, privacy presence and fact body bounds.
    ///
    /// # Errors
    /// Returns a typed error; nothing is silently repaired.
    pub fn validate(&self) -> Result<(), LayerError> {
        check_version(self.version)?;
        check_contract(&self.contract, &FACT_V1)?;
        check_channel(
            &self.origin,
            &[
                OriginChannel::Connector,
                OriginChannel::DocumentSource,
                OriginChannel::BrowserAddon,
                OriginChannel::Plugin,
                OriginChannel::Core,
            ],
            "fact origin channel not allowed",
        )?;
        self.body.validate()
    }
}

impl<'de> Deserialize<'de> for FactEnvelope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawFactEnvelope::deserialize(deserializer)?;
        let env = FactEnvelope {
            version: raw.version,
            contract: raw.contract,
            origin: raw.origin,
            source_class: raw.source_class,
            provenance: raw.provenance,
            privacy: raw.privacy,
            body: raw.body,
        };
        env.validate().map_err(serde::de::Error::custom)?;
        Ok(env)
    }
}

/// Origin channel of an Intent (ADR-0039 §3.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentChannel {
    Key,
    BrailleKey,
    Pointer,
    Extension,
    Command,
    Map,
}

/// Normalised intent payload; never enters FUSE.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IntentBody {
    Key {
        keycode: u32,
        modifiers: u8,
        pressed: bool,
    },
    BrailleKey {
        dots: u8,
    },
    Pointer {
        button: u8,
        gesture: u8,
    },
    Command {
        command: u16,
    },
    VirtualAction {
        action: u16,
        target_seq: u64,
    },
    Synthetic {
        target_seq: u64,
        action: u16,
    },
    PluginRequest {
        request: u32,
    },
    Map {
        cell: u16,
        action: u8,
    },
}

impl IntentBody {
    fn valid_for(&self, channel: IntentChannel) -> bool {
        match channel {
            IntentChannel::Key => matches!(self, IntentBody::Key { .. }),
            IntentChannel::BrailleKey => matches!(self, IntentBody::BrailleKey { .. }),
            IntentChannel::Pointer => matches!(self, IntentBody::Pointer { .. }),
            IntentChannel::Command => matches!(
                self,
                IntentBody::Command { .. }
                    | IntentBody::VirtualAction { .. }
                    | IntentBody::Synthetic { .. }
            ),
            IntentChannel::Extension => matches!(
                self,
                IntentBody::PluginRequest { .. } | IntentBody::VirtualAction { .. }
            ),
            IntentChannel::Map => matches!(self, IntentBody::Map { .. }),
        }
    }
}

/// Intent envelope: keyboard/braille/pointer, command, virtual action, synthetic-node
/// interaction or plugin request with an explicit deadline and cancellation id.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct IntentEnvelope {
    pub version: u16,
    pub contract: ContractVersion,
    pub origin: Origin,
    pub provenance: Provenance,
    pub privacy: PrivacyMark,
    pub channel: IntentChannel,
    pub deadline_ms: u32,
    pub cancellation_id: u64,
    pub body: IntentBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIntentEnvelope {
    version: u16,
    contract: ContractVersion,
    origin: Origin,
    provenance: Provenance,
    privacy: PrivacyMark,
    channel: IntentChannel,
    deadline_ms: u32,
    cancellation_id: u64,
    body: IntentBody,
}

impl IntentEnvelope {
    /// Validate version, contract, origin, deadline, cancellation id and body/channel match.
    ///
    /// # Errors
    /// Returns a typed error on any malformed field.
    pub fn validate(&self) -> Result<(), LayerError> {
        check_version(self.version)?;
        check_contract(&self.contract, &INTENT_V1)?;
        check_channel(
            &self.origin,
            &[
                OriginChannel::Input,
                OriginChannel::BrailleInput,
                OriginChannel::PointerInput,
                OriginChannel::Plugin,
                OriginChannel::Command,
                OriginChannel::Map,
                OriginChannel::Presentation,
                OriginChannel::Core,
            ],
            "intent origin channel not allowed",
        )?;
        if self.deadline_ms == 0 || self.deadline_ms > MAX_DEADLINE_MS {
            return Err(LayerError::Range {
                field: "intent.deadline_ms",
                value: u64::from(self.deadline_ms),
                min: 1,
                max: u64::from(MAX_DEADLINE_MS),
            });
        }
        if self.cancellation_id == 0 {
            return Err(LayerError::BelowMinimum {
                field: "intent.cancellation_id",
                value: 0,
                min: 1,
            });
        }
        if !self.body.valid_for(self.channel) {
            return Err(LayerError::Malformed {
                field: "intent.body",
                detail: "body does not match the intent channel",
            });
        }
        if self.channel == IntentChannel::Extension
            && !matches!(
                self.provenance.trust,
                TrustTier::T2FirstParty | TrustTier::T3Untrusted
            )
        {
            return Err(LayerError::Malformed {
                field: "intent.provenance.trust",
                detail: "extension intents must be T2 or T3",
            });
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for IntentEnvelope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawIntentEnvelope::deserialize(deserializer)?;
        let env = IntentEnvelope {
            version: raw.version,
            contract: raw.contract,
            origin: raw.origin,
            provenance: raw.provenance,
            privacy: raw.privacy,
            channel: raw.channel,
            deadline_ms: raw.deadline_ms,
            cancellation_id: raw.cancellation_id,
            body: raw.body,
        };
        env.validate().map_err(serde::de::Error::custom)?;
        Ok(env)
    }
}

/// Feedback envelope: the only carrier of `ExpEvent`. Produced by the core process after an
/// Intent completes on an eligible node; never a Fact, never fused, never from a plugin.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FeedbackEnvelope {
    pub version: u16,
    pub contract: ContractVersion,
    pub origin: Origin,
    pub provenance: Provenance,
    pub privacy: PrivacyMark,
    pub event: ExpEvent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFeedbackEnvelope {
    version: u16,
    contract: ContractVersion,
    origin: Origin,
    provenance: Provenance,
    privacy: PrivacyMark,
    event: ExpEvent,
}

impl FeedbackEnvelope {
    /// Validate version, contract, core origin, `Normal` privacy marker and event ranges.
    ///
    /// # Errors
    /// Returns a typed error; a non-`Normal` marker fails closed.
    pub fn validate(&self) -> Result<(), LayerError> {
        check_version(self.version)?;
        check_contract(&self.contract, &EXP_V1)?;
        check_channel(
            &self.origin,
            &[OriginChannel::Core, OriginChannel::Presentation],
            "feedback origin must be core or presentation",
        )?;
        require_feedback_privacy(self.privacy)?;
        if self.provenance.trust != TrustTier::T0Core {
            return Err(LayerError::Malformed {
                field: "feedback.provenance.trust",
                detail: "feedback signals are derived only by the core process",
            });
        }
        self.event.validate()
    }
}

impl<'de> Deserialize<'de> for FeedbackEnvelope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawFeedbackEnvelope::deserialize(deserializer)?;
        let env = FeedbackEnvelope {
            version: raw.version,
            contract: raw.contract,
            origin: raw.origin,
            provenance: raw.provenance,
            privacy: raw.privacy,
            event: raw.event,
        };
        env.validate().map_err(serde::de::Error::custom)?;
        Ok(env)
    }
}

/// Output intent body for L6/L7 (PresIr, speech, braille, cue, pointer).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutputBody {
    PresIr {
        revision: u64,
        utterances: u16,
        cancellable: bool,
    },
    Speech {
        utterance: u64,
        cancel_previous: bool,
    },
    Braille {
        cells: u16,
    },
    Cue {
        cue: u16,
    },
    Pointer {
        target: u64,
        movement: u8,
    },
}

impl OutputBody {
    fn validate(&self) -> Result<(), LayerError> {
        match self {
            OutputBody::PresIr {
                utterances,
                cancellable: _,
                revision: _,
            } => {
                if *utterances > MAX_OUTPUT_UTTERANCES {
                    return Err(LayerError::OutOfBounds {
                        field: "output.utterances",
                        value: u64::from(*utterances),
                        max: u64::from(MAX_OUTPUT_UTTERANCES),
                    });
                }
                Ok(())
            }
            OutputBody::Speech { utterance, .. } => {
                if *utterance == 0 {
                    return Err(LayerError::BelowMinimum {
                        field: "output.utterance",
                        value: 0,
                        min: 1,
                    });
                }
                Ok(())
            }
            OutputBody::Braille { cells } => {
                if *cells > MAX_BRAILLE_CELLS {
                    return Err(LayerError::OutOfBounds {
                        field: "output.cells",
                        value: u64::from(*cells),
                        max: u64::from(MAX_BRAILLE_CELLS),
                    });
                }
                Ok(())
            }
            OutputBody::Cue { .. } | OutputBody::Pointer { .. } => Ok(()),
        }
    }
}

/// Output-intent envelope (speech/braille/cues/pointer). No optional layer has a handle to it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct OutputEnvelope {
    pub version: u16,
    pub contract: ContractVersion,
    pub origin: Origin,
    pub provenance: Provenance,
    pub privacy: PrivacyMark,
    pub body: OutputBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOutputEnvelope {
    version: u16,
    contract: ContractVersion,
    origin: Origin,
    provenance: Provenance,
    privacy: PrivacyMark,
    body: OutputBody,
}

impl OutputEnvelope {
    /// Validate version, contract, origin, privacy and output bounds.
    ///
    /// # Errors
    /// Returns a typed error; secret/redacted/unknown output markers fail closed.
    pub fn validate(&self) -> Result<(), LayerError> {
        check_version(self.version)?;
        check_contract(&self.contract, &OUTPUT_V1)?;
        check_channel(
            &self.origin,
            &[OriginChannel::Presentation, OriginChannel::Core],
            "output origin must be presentation or core",
        )?;
        if !matches!(self.privacy, PrivacyMark::Normal | PrivacyMark::Restricted) {
            return Err(LayerError::PrivacyNotEligible(self.privacy));
        }
        if !matches!(
            self.provenance.trust,
            TrustTier::T0Core | TrustTier::T1Platform
        ) {
            return Err(LayerError::Malformed {
                field: "output.provenance.trust",
                detail: "output intent must come from core or platform trust",
            });
        }
        self.body.validate()
    }
}

impl<'de> Deserialize<'de> for OutputEnvelope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawOutputEnvelope::deserialize(deserializer)?;
        let env = OutputEnvelope {
            version: raw.version,
            contract: raw.contract,
            origin: raw.origin,
            provenance: raw.provenance,
            privacy: raw.privacy,
            body: raw.body,
        };
        env.validate().map_err(serde::de::Error::custom)?;
        Ok(env)
    }
}

/// Any of the four envelope families.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "family",
    content = "envelope",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Envelope {
    Fact(FactEnvelope),
    Intent(IntentEnvelope),
    Feedback(FeedbackEnvelope),
    Output(OutputEnvelope),
}

impl Envelope {
    /// Validate whichever family is present.
    ///
    /// # Errors
    /// Returns the inner validation error.
    pub fn validate(&self) -> Result<(), LayerError> {
        match self {
            Envelope::Fact(e) => e.validate(),
            Envelope::Intent(e) => e.validate(),
            Envelope::Feedback(e) => e.validate(),
            Envelope::Output(e) => e.validate(),
        }
    }

    /// The family of this envelope.
    #[must_use]
    pub const fn family(&self) -> EnvelopeFamily {
        match self {
            Envelope::Fact(_) => EnvelopeFamily::Fact,
            Envelope::Intent(_) => EnvelopeFamily::Intent,
            Envelope::Feedback(_) => EnvelopeFamily::Feedback,
            Envelope::Output(_) => EnvelopeFamily::Output,
        }
    }

    /// The privacy marker, always present.
    #[must_use]
    pub const fn privacy(&self) -> PrivacyMark {
        match self {
            Envelope::Fact(e) => e.privacy,
            Envelope::Intent(e) => e.privacy,
            Envelope::Feedback(e) => e.privacy,
            Envelope::Output(e) => e.privacy,
        }
    }

    /// The origin, always present.
    #[must_use]
    pub const fn origin(&self) -> &Origin {
        match self {
            Envelope::Fact(e) => &e.origin,
            Envelope::Intent(e) => &e.origin,
            Envelope::Feedback(e) => &e.origin,
            Envelope::Output(e) => &e.origin,
        }
    }
}

/// Whether a model group code is a fact-carrying semantic/evidence group or an augmentation
/// group (used by descriptor/envelope conformance tests).
#[must_use]
pub fn fact_group_code_known(code: u16) -> bool {
    if augmentation_group_by_code(code).is_some() {
        return true;
    }
    match gorca_model::sem::GroupCode(code).classify() {
        gorca_model::sem::GroupClass::Semantic(g) => !g.is_primary_only(),
        gorca_model::sem::GroupClass::Evidence(_) => true,
        gorca_model::sem::GroupClass::Unregistered(_) => false,
    }
}

/// Whether a code is an evidence group (bit 15 set).
#[must_use]
pub const fn is_evidence_code(code: u16) -> bool {
    code & EVIDENCE_BIT != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounds::ENVELOPE_SCHEMA_VERSION;

    fn origin(channel: OriginChannel) -> Origin {
        Origin {
            channel,
            slot: 3,
            generation: 9,
            scope: Some(HashedScopeKey::from_hmac_tag(42)),
        }
    }

    fn provenance(trust: TrustTier) -> Provenance {
        Provenance {
            trust,
            seq: 11,
            basis: Basis::DocRev(4),
        }
    }

    fn fact() -> FactEnvelope {
        FactEnvelope {
            version: ENVELOPE_SCHEMA_VERSION,
            contract: FACT_V1,
            origin: origin(OriginChannel::Connector),
            source_class: SourceClass::Primary,
            provenance: provenance(TrustTier::T0Core),
            privacy: PrivacyMark::Secret,
            body: FactBody {
                change: FactChange::Assert,
                group: 1,
                value: Some(FactValueWire::Text {
                    text: "Close".to_owned(),
                }),
                confidence_milli: Some(1000),
                ttl_ms: None,
            },
        }
    }

    fn intent() -> IntentEnvelope {
        IntentEnvelope {
            version: ENVELOPE_SCHEMA_VERSION,
            contract: INTENT_V1,
            origin: origin(OriginChannel::Input),
            provenance: provenance(TrustTier::T0Core),
            privacy: PrivacyMark::Normal,
            channel: IntentChannel::Key,
            deadline_ms: 50,
            cancellation_id: 7,
            body: IntentBody::Key {
                keycode: 0x24,
                modifiers: 0,
                pressed: true,
            },
        }
    }

    fn sample_event() -> ExpEvent {
        ExpEvent {
            seq: 1,
            day: 100,
            scope: HashedScopeKey::from_hmac_tag(7),
            mode: 0,
            channel: 0,
            command: 1,
            prev_command: None,
            node: crate::experience::NodeClass {
                role: 8,
                parent_role: 4,
                depth: 1,
                flags: 0,
                children: 1,
                has_text: true,
                view_mask: 1,
                status: 0,
                landmark: 0,
            },
            outcome: 0,
            dwell: 1,
            chooser_rank: None,
            item_class: 0,
        }
    }

    fn feedback() -> FeedbackEnvelope {
        FeedbackEnvelope {
            version: ENVELOPE_SCHEMA_VERSION,
            contract: EXP_V1,
            origin: origin(OriginChannel::Core),
            provenance: provenance(TrustTier::T0Core),
            privacy: PrivacyMark::Normal,
            event: sample_event(),
        }
    }

    fn output() -> OutputEnvelope {
        OutputEnvelope {
            version: ENVELOPE_SCHEMA_VERSION,
            contract: OUTPUT_V1,
            origin: origin(OriginChannel::Presentation),
            provenance: provenance(TrustTier::T0Core),
            privacy: PrivacyMark::Normal,
            body: OutputBody::Speech {
                utterance: 21,
                cancel_previous: true,
            },
        }
    }

    #[test]
    fn four_families_roundtrip_with_deny_unknown_fields() {
        let envelopes = [
            Envelope::Fact(fact()),
            Envelope::Intent(intent()),
            Envelope::Feedback(feedback()),
            Envelope::Output(output()),
        ];
        for env in &envelopes {
            env.validate().unwrap();
            let json = serde_json::to_string(env).unwrap();
            let back: Envelope = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, env);
            let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
            value
                .as_object_mut()
                .unwrap()
                .insert("extra".to_owned(), serde_json::Value::Bool(true));
            assert!(serde_json::from_str::<Envelope>(&value.to_string()).is_err());
        }
        assert_eq!(envelopes[0].family(), EnvelopeFamily::Fact);
        assert_eq!(envelopes[1].family(), EnvelopeFamily::Intent);
        assert_eq!(envelopes[2].family(), EnvelopeFamily::Feedback);
        assert_eq!(envelopes[3].family(), EnvelopeFamily::Output);
        assert_eq!(envelopes[0].privacy(), PrivacyMark::Secret);
        assert_eq!(envelopes[1].origin().channel, OriginChannel::Input);
    }

    #[test]
    fn version_and_contract_mismatch_fail_on_deserialize() {
        let mut bad = fact();
        bad.version = 2;
        assert!(matches!(
            bad.validate(),
            Err(LayerError::UnsupportedVersion {
                found: 2,
                expected: 1
            })
        ));
        let bad_json = serde_json::to_string(&bad).unwrap();
        assert!(serde_json::from_str::<FactEnvelope>(&bad_json).is_err());

        let mut wrong_contract = fact();
        wrong_contract.contract = INTENT_V1;
        let json = serde_json::to_string(&wrong_contract).unwrap();
        assert!(serde_json::from_str::<FactEnvelope>(&json).is_err());

        let mut unknown_contract = fact();
        unknown_contract.contract = ContractVersion {
            id: crate::version::ContractId::Fact,
            version: std::borrow::Cow::Borrowed("gorca.fact.v99"),
        };
        assert!(matches!(
            unknown_contract.validate(),
            Err(LayerError::UnknownContractVersion { .. })
        ));

        let mut bad_intent = intent();
        bad_intent.version = 0;
        assert!(
            serde_json::from_str::<IntentEnvelope>(&serde_json::to_string(&bad_intent).unwrap())
                .is_err()
        );
        let mut bad_feedback = feedback();
        bad_feedback.version = 9;
        assert!(
            serde_json::from_str::<FeedbackEnvelope>(
                &serde_json::to_string(&bad_feedback).unwrap()
            )
            .is_err()
        );
        let mut bad_output = output();
        bad_output.version = 9;
        assert!(
            serde_json::from_str::<OutputEnvelope>(&serde_json::to_string(&bad_output).unwrap())
                .is_err()
        );
    }

    #[test]
    fn missing_privacy_marker_is_rejected_never_defaulted() {
        for env in [
            serde_json::to_value(Envelope::Fact(fact())).unwrap(),
            serde_json::to_value(Envelope::Intent(intent())).unwrap(),
            serde_json::to_value(Envelope::Feedback(feedback())).unwrap(),
            serde_json::to_value(Envelope::Output(output())).unwrap(),
        ] {
            let mut value = env;
            value["envelope"].as_object_mut().unwrap().remove("privacy");
            assert!(serde_json::from_value::<Envelope>(value).is_err());
        }
        let bad = r#"{"family":"output","envelope":{"version":1,"contract":{"id":"output","version":"gorca.output.v1"},"origin":{"channel":"presentation","slot":1,"generation":1,"scope":null},"provenance":{"trust":"t0","seq":1,"basis":"none"},"privacy":"secret","body":{"kind":"cue","cue":1}}}"#;
        assert!(serde_json::from_str::<Envelope>(bad).is_err());
    }

    #[test]
    fn fact_body_bounds_group_and_change_validation() {
        let mut absent = fact();
        absent.body = FactBody {
            change: FactChange::Absent,
            group: 1,
            value: None,
            confidence_milli: None,
            ttl_ms: None,
        };
        absent.validate().unwrap();
        let mut retract = absent.clone();
        retract.body.change = FactChange::Retract;
        retract.validate().unwrap();

        let mut bad = absent.clone();
        bad.body.value = Some(FactValueWire::Flag { value: true });
        assert!(bad.validate().is_err());

        let mut bad = fact();
        bad.body.group = 18;
        bad.body.value = Some(FactValueWire::Text {
            text: "x".to_owned(),
        });
        assert!(
            bad.validate().is_err(),
            "primary-only group cannot be asserted"
        );

        let mut bad = fact();
        bad.body.group = 999;
        assert!(bad.validate().is_err());

        let mut bad = fact();
        bad.body.confidence_milli = Some(1001);
        assert!(bad.validate().is_err());

        let mut bad = fact();
        bad.body.ttl_ms = Some(0);
        assert!(bad.validate().is_err());
        bad.body.ttl_ms = Some(MAX_FACT_TTL_MS + 1);
        assert!(bad.validate().is_err());

        let mut bad = fact();
        bad.body.value = Some(FactValueWire::Text {
            text: "x".repeat(MAX_FACT_TEXT_BYTES + 1),
        });
        assert!(bad.validate().is_err());

        let mut bad = fact();
        bad.origin.channel = OriginChannel::OutputBackend;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn fact_augmentation_groups_accept_their_wire_shapes() {
        let mut nav = fact();
        nav.body.group = crate::augmentation::AugmentationGroup::NavQuicknavHint.wire_code();
        nav.body.value = Some(FactValueWire::Triple {
            parts: [5, 900, 950],
        });
        nav.privacy = PrivacyMark::Normal;
        nav.validate().unwrap();

        let mut bad = fact();
        bad.body.group = crate::augmentation::AugmentationGroup::NavQuicknavHint.wire_code();
        bad.body.value = Some(FactValueWire::Text {
            text: "not a hint".to_owned(),
        });
        assert!(bad.validate().is_err());

        let mut annotation = fact();
        annotation.body.group =
            crate::augmentation::AugmentationGroup::ContentDescriptionAnnotation.wire_code();
        annotation.body.value = Some(FactValueWire::Text {
            text: "annotation".to_owned(),
        });
        annotation.validate().unwrap();
    }

    #[test]
    fn intent_channel_body_deadline_and_cancellation_validation() {
        intent().validate().unwrap();
        let mut bad = intent();
        bad.channel = IntentChannel::Pointer;
        assert!(bad.validate().is_err());
        let mut bad = intent();
        bad.deadline_ms = 0;
        assert!(bad.validate().is_err());
        bad.deadline_ms = MAX_DEADLINE_MS + 1;
        assert!(bad.validate().is_err());
        let mut bad = intent();
        bad.cancellation_id = 0;
        assert!(bad.validate().is_err());
        let mut bad = intent();
        bad.origin.channel = OriginChannel::OutputBackend;
        assert!(bad.validate().is_err());
        let mut ext = intent();
        ext.channel = IntentChannel::Extension;
        ext.origin.channel = OriginChannel::Plugin;
        ext.provenance.trust = TrustTier::T3Untrusted;
        ext.body = IntentBody::PluginRequest { request: 3 };
        ext.validate().unwrap();
        ext.provenance.trust = TrustTier::T0Core;
        assert!(ext.validate().is_err());
    }

    #[test]
    fn feedback_privacy_and_origin_are_fail_closed() {
        feedback().validate().unwrap();
        for mark in PrivacyMark::ALL {
            if mark == PrivacyMark::Normal {
                continue;
            }
            let mut bad = feedback();
            bad.privacy = mark;
            assert!(matches!(
                bad.validate(),
                Err(LayerError::PrivacyNotEligible(_))
            ));
            assert!(
                serde_json::from_str::<FeedbackEnvelope>(&serde_json::to_string(&bad).unwrap())
                    .is_err()
            );
        }
        let mut bad = feedback();
        bad.origin.channel = OriginChannel::Plugin;
        assert!(bad.validate().is_err());
        let mut bad = feedback();
        bad.provenance.trust = TrustTier::T2FirstParty;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn output_bounds_and_privacy() {
        output().validate().unwrap();
        let mut bad = output();
        bad.body = OutputBody::PresIr {
            revision: 1,
            utterances: MAX_OUTPUT_UTTERANCES + 1,
            cancellable: true,
        };
        assert!(bad.validate().is_err());
        let mut bad = output();
        bad.body = OutputBody::Braille {
            cells: MAX_BRAILLE_CELLS + 1,
        };
        assert!(bad.validate().is_err());
        let mut bad = output();
        bad.body = OutputBody::Speech {
            utterance: 0,
            cancel_previous: false,
        };
        assert!(bad.validate().is_err());
        for mark in PrivacyMark::ALL {
            let mut env = output();
            env.privacy = mark;
            let result = env.validate();
            if matches!(mark, PrivacyMark::Normal | PrivacyMark::Restricted) {
                assert_eq!(result, Ok(()));
            } else {
                assert!(matches!(result, Err(LayerError::PrivacyNotEligible(_))));
            }
        }
    }

    #[test]
    fn fact_group_codes_known() {
        for group in gorca_model::sem::Group::ALL {
            let code = u16::from(group.code());
            if augmentation_group_by_code(code).is_some() {
                assert!(fact_group_code_known(code), "{group:?}");
            } else {
                assert_eq!(
                    fact_group_code_known(code),
                    !group.is_primary_only(),
                    "{group:?}"
                );
            }
        }
        for code in [0x8000u16, 0x8006, 0x8007, 0x8008] {
            assert!(fact_group_code_known(code));
            assert!(is_evidence_code(code));
        }
        assert!(!fact_group_code_known(999));
        assert!(!is_evidence_code(1));
    }
}
