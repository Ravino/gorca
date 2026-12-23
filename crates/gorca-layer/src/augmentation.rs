// SPDX-License-Identifier: GPL-3.0-or-later
//! Append-only navigation-augmentation fact groups contributed by plugins/extensions
//! (ADR-0039 §3.7, ADR-0024/ADR-0031 unchanged in 0.8; no WIT bump).
//!
//! The wire codes continue the `gorca-model` registries: evidence kinds from `0x8007`
//! (bit 15 set) and annotation groups from slot 24. A plugin cannot assert observed roles,
//! names or flags through these groups: only `Inferred`/`Annotation` source classes are
//! accepted, trust is T2/T3, T3 inference is capped at `Probable`, and annotation groups are
//! `Annotation` only. Registration into `gorca-model`/`gorca-ext-api` mirrors these values
//! (the append-only invariant is tested against the model baseline).

use serde::{Deserialize, Serialize};

use crate::bounds::{
    DEFAULT_AUGMENTATION_TTL_MS, ENVELOPE_SCHEMA_VERSION, EVIDENCE_BIT, MAX_ANNOTATION_BYTES,
    MAX_FACT_TTL_MS, MAX_LAYER_ID_LEN,
};
use crate::codes::{ConfClass, SourceClass, TrustTier};
use crate::error::LayerError;

/// Schema version of the augmentation fact wire payload.
pub const AUGMENTATION_SCHEMA_VERSION: u16 = ENVELOPE_SCHEMA_VERSION;
/// First evidence code after the existing `gorca-model` evidence registry (`0x8006`).
pub const AUGMENTATION_EVIDENCE_BASE: u16 = EVIDENCE_BIT | 0x0007;
/// First semantic group slot after the existing `gorca-model` group registry (`ErrorText` 23).
pub const AUGMENTATION_ANNOTATION_BASE: u16 = 24;

/// Class of an augmentation group.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AugmentationClass {
    /// Evidence group (bit 15 set), read only by explicit chooser/elements surfaces.
    Evidence,
    /// Annotation group (class `Annotation`), spoken only by an explicit command/chooser item.
    Annotation,
}

/// Append-only augmentation group registry (ADR-0039 §3.7). New groups may only be appended.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AugmentationGroup {
    /// `nav.quicknav_hint` = `(class_code, priority_milli, confidence_milli)` evidence.
    NavQuicknavHint,
    /// `nav.landmark_hint` evidence.
    NavLandmarkHint,
    /// `content.description_annotation` text annotation.
    ContentDescriptionAnnotation,
    /// `content.image_alt_annotation` text annotation.
    ContentImageAltAnnotation,
}

impl AugmentationGroup {
    /// Every group in append-only order.
    pub const ALL: [AugmentationGroup; 4] = [
        AugmentationGroup::NavQuicknavHint,
        AugmentationGroup::NavLandmarkHint,
        AugmentationGroup::ContentDescriptionAnnotation,
        AugmentationGroup::ContentImageAltAnnotation,
    ];

    /// The stable ADR-0039 group name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            AugmentationGroup::NavQuicknavHint => "nav.quicknav_hint",
            AugmentationGroup::NavLandmarkHint => "nav.landmark_hint",
            AugmentationGroup::ContentDescriptionAnnotation => "content.description_annotation",
            AugmentationGroup::ContentImageAltAnnotation => "content.image_alt_annotation",
        }
    }

    /// The wire group code (continues the model registries).
    #[must_use]
    pub const fn wire_code(self) -> u16 {
        match self {
            AugmentationGroup::NavQuicknavHint => AUGMENTATION_EVIDENCE_BASE,
            AugmentationGroup::NavLandmarkHint => AUGMENTATION_EVIDENCE_BASE + 1,
            AugmentationGroup::ContentDescriptionAnnotation => AUGMENTATION_ANNOTATION_BASE,
            AugmentationGroup::ContentImageAltAnnotation => AUGMENTATION_ANNOTATION_BASE + 1,
        }
    }

    /// Group class.
    #[must_use]
    pub const fn class(self) -> AugmentationClass {
        match self {
            AugmentationGroup::NavQuicknavHint | AugmentationGroup::NavLandmarkHint => {
                AugmentationClass::Evidence
            }
            AugmentationGroup::ContentDescriptionAnnotation
            | AugmentationGroup::ContentImageAltAnnotation => AugmentationClass::Annotation,
        }
    }

    /// True for evidence groups (bit 15 set).
    #[must_use]
    pub const fn is_evidence(self) -> bool {
        self.wire_code() & EVIDENCE_BIT != 0
    }

    /// Decode a wire code; `None` for any code outside the augmentation registry.
    #[must_use]
    pub fn from_wire_code(code: u16) -> Option<Self> {
        Self::ALL.iter().copied().find(|g| g.wire_code() == code)
    }

    /// Decode a group name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|g| g.name() == name)
    }

    /// Augmentation groups never substitute observed roles/names: always false.
    #[must_use]
    pub const fn overrides_observed(self) -> bool {
        match self {
            AugmentationGroup::NavQuicknavHint
            | AugmentationGroup::NavLandmarkHint
            | AugmentationGroup::ContentDescriptionAnnotation
            | AugmentationGroup::ContentImageAltAnnotation => false,
        }
    }

    /// Whether a group participates in the fused Text view in 0.8: always false.
    #[must_use]
    pub const fn used_for_text_view(self) -> bool {
        match self {
            AugmentationGroup::NavQuicknavHint
            | AugmentationGroup::NavLandmarkHint
            | AugmentationGroup::ContentDescriptionAnnotation
            | AugmentationGroup::ContentImageAltAnnotation => false,
        }
    }
}

/// Verify the append-only invariant between two snapshots of the registry: the previous list
/// must be a prefix of the current list and every appended wire code must be strictly greater
/// than every earlier code in its namespace.
///
/// # Errors
/// Returns [`LayerError::AppendOnlyViolation`] on removal, reordering or a non-monotone append.
pub fn check_append_only(
    previous: &[AugmentationGroup],
    current: &[AugmentationGroup],
) -> Result<(), LayerError> {
    if previous.len() > current.len() {
        return Err(LayerError::AppendOnlyViolation(
            "existing augmentation group removed",
        ));
    }
    for (old, new) in previous.iter().zip(current.iter()) {
        if old != new {
            return Err(LayerError::AppendOnlyViolation(
                "existing augmentation group changed or reordered",
            ));
        }
    }
    let mut last_evidence: Option<u16> = None;
    let mut last_annotation: Option<u16> = None;
    for (i, group) in current.iter().enumerate() {
        let code = group.wire_code();
        if current[..i].iter().any(|g| g.wire_code() == code) {
            return Err(LayerError::AppendOnlyViolation("duplicate wire code"));
        }
        if current[..i].iter().any(|g| g.name() == group.name()) {
            return Err(LayerError::AppendOnlyViolation("duplicate group name"));
        }
        if group.is_evidence() {
            if let Some(last) = last_evidence
                && code <= last
            {
                return Err(LayerError::AppendOnlyViolation(
                    "evidence codes must be strictly increasing",
                ));
            }
            last_evidence = Some(code);
        } else {
            if let Some(last) = last_annotation
                && code <= last
            {
                return Err(LayerError::AppendOnlyViolation(
                    "annotation codes must be strictly increasing",
                ));
            }
            last_annotation = Some(code);
        }
    }
    Ok(())
}

/// Validate the built-in registry itself.
///
/// # Errors
/// Returns [`LayerError::AppendOnlyViolation`] if the built-in order or codes are broken.
pub fn validate_registry() -> Result<(), LayerError> {
    check_append_only(&[], &AugmentationGroup::ALL)
}

/// Navigation-hint payload `(class_code, priority_milli, confidence_milli)`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavHintPayload {
    pub class_code: u16,
    pub priority_milli: u16,
    pub confidence_milli: u16,
}

impl NavHintPayload {
    /// Validate milli ranges.
    ///
    /// # Errors
    /// Returns [`LayerError::OutOfBounds`] when a milli field exceeds 1000.
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.priority_milli > 1000 {
            return Err(LayerError::OutOfBounds {
                field: "nav_hint.priority_milli",
                value: u64::from(self.priority_milli),
                max: 1000,
            });
        }
        if self.confidence_milli > 1000 {
            return Err(LayerError::OutOfBounds {
                field: "nav_hint.confidence_milli",
                value: u64::from(self.confidence_milli),
                max: 1000,
            });
        }
        Ok(())
    }
}

/// Kind of an augmentation payload.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AugmentationValueKind {
    NavHint,
    Annotation,
}

/// Payload of an augmentation fact, keyed by group class.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AugmentationValue {
    pub kind: AugmentationValueKind,
    pub nav_hint: Option<NavHintPayload>,
    pub text: Option<String>,
}

impl AugmentationValue {
    /// Build a navigation-hint value.
    #[must_use]
    pub const fn nav_hint(hint: NavHintPayload) -> Self {
        Self {
            kind: AugmentationValueKind::NavHint,
            nav_hint: Some(hint),
            text: None,
        }
    }

    /// Build an annotation text value.
    #[must_use]
    pub fn annotation(text: impl Into<String>) -> Self {
        Self {
            kind: AugmentationValueKind::Annotation,
            nav_hint: None,
            text: Some(text.into()),
        }
    }

    fn validate_for(&self, group: AugmentationGroup) -> Result<(), LayerError> {
        match group.class() {
            AugmentationClass::Evidence => {
                if self.kind != AugmentationValueKind::NavHint
                    || self.text.is_some()
                    || self.nav_hint.is_none()
                {
                    return Err(LayerError::InvalidAugmentation(
                        "evidence group requires a nav-hint value only",
                    ));
                }
                if let Some(hint) = &self.nav_hint {
                    hint.validate()?;
                }
                Ok(())
            }
            AugmentationClass::Annotation => {
                if self.kind != AugmentationValueKind::Annotation || self.nav_hint.is_some() {
                    return Err(LayerError::InvalidAugmentation(
                        "annotation group requires an annotation value only",
                    ));
                }
                let Some(text) = &self.text else {
                    return Err(LayerError::InvalidAugmentation("annotation text missing"));
                };
                if text.is_empty() {
                    return Err(LayerError::InvalidAugmentation("annotation text is empty"));
                }
                if text.len() > MAX_ANNOTATION_BYTES {
                    return Err(LayerError::OutOfBounds {
                        field: "annotation.text",
                        value: text.len() as u64,
                        max: MAX_ANNOTATION_BYTES as u64,
                    });
                }
                if text.contains('\0')
                    || text
                        .chars()
                        .any(|c| c.is_control() && c != '\n' && c != '\t')
                {
                    return Err(LayerError::InvalidAugmentation(
                        "annotation text contains a control character",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// One navigation-augmentation fact contributed by a plugin/extension (append-only group,
/// `Inferred`/`Annotation` class, taint, TTL, anchors, revocation).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AugmentationFact {
    pub version: u16,
    pub group: AugmentationGroup,
    pub source_class: SourceClass,
    pub trust: TrustTier,
    pub p_milli: u16,
    pub ttl_ms: Option<u32>,
    pub anchor: Option<u64>,
    pub value: AugmentationValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAugmentationFact {
    version: u16,
    group: AugmentationGroup,
    source_class: SourceClass,
    trust: TrustTier,
    p_milli: u16,
    ttl_ms: Option<u32>,
    anchor: Option<u64>,
    value: AugmentationValue,
}

impl AugmentationFact {
    /// The confidence class recomputed from `p_milli`; a source-supplied class is never trusted.
    #[must_use]
    pub const fn confidence_class(&self) -> ConfClass {
        ConfClass::from_p_milli(self.p_milli)
    }

    /// Resolved TTL (explicit or the 5-minute annotation/inferred default).
    #[must_use]
    pub fn resolved_ttl_ms(&self) -> u32 {
        self.ttl_ms.unwrap_or(DEFAULT_AUGMENTATION_TTL_MS)
    }

    /// Validate group, class, trust, confidence cap, TTL and payload shape.
    ///
    /// # Errors
    /// Returns a typed error; a group cannot be used to assert observed data.
    pub fn validate(&self) -> Result<(), LayerError> {
        if self.version != AUGMENTATION_SCHEMA_VERSION {
            return Err(LayerError::UnsupportedVersion {
                found: u64::from(self.version),
                expected: u64::from(AUGMENTATION_SCHEMA_VERSION),
            });
        }
        match self.group.class() {
            AugmentationClass::Evidence => {
                if !matches!(
                    self.source_class,
                    SourceClass::Inferred | SourceClass::Annotation
                ) {
                    return Err(LayerError::InvalidAugmentation(
                        "augmentation facts must be Inferred or Annotation",
                    ));
                }
            }
            AugmentationClass::Annotation => {
                if self.source_class != SourceClass::Annotation {
                    return Err(LayerError::InvalidAugmentation(
                        "annotation groups require the Annotation source class",
                    ));
                }
            }
        }
        if !matches!(self.trust, TrustTier::T2FirstParty | TrustTier::T3Untrusted) {
            return Err(LayerError::InvalidAugmentation(
                "augmentation trust must be T2 or T3",
            ));
        }
        if self.p_milli > 1000 {
            return Err(LayerError::OutOfBounds {
                field: "augmentation.p_milli",
                value: u64::from(self.p_milli),
                max: 1000,
            });
        }
        if self.trust == TrustTier::T3Untrusted
            && self.confidence_class().code() < ConfClass::Probable.code()
        {
            return Err(LayerError::InvalidAugmentation(
                "T3 inference is capped at Probable",
            ));
        }
        if let Some(ttl) = self.ttl_ms
            && (ttl == 0 || ttl > MAX_FACT_TTL_MS)
        {
            return Err(LayerError::Range {
                field: "augmentation.ttl_ms",
                value: u64::from(ttl),
                min: 1,
                max: u64::from(MAX_FACT_TTL_MS),
            });
        }
        self.value.validate_for(self.group)
    }

    /// True when the group code names a known augmentation group and the payload is valid.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.validate().is_ok()
    }
}

impl TryFrom<RawAugmentationFact> for AugmentationFact {
    type Error = LayerError;

    fn try_from(raw: RawAugmentationFact) -> Result<Self, Self::Error> {
        let fact = AugmentationFact {
            version: raw.version,
            group: raw.group,
            source_class: raw.source_class,
            trust: raw.trust,
            p_milli: raw.p_milli,
            ttl_ms: raw.ttl_ms,
            anchor: raw.anchor,
            value: raw.value,
        };
        fact.validate()?;
        Ok(fact)
    }
}

impl<'de> Deserialize<'de> for AugmentationFact {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawAugmentationFact::deserialize(deserializer)?;
        AugmentationFact::try_from(raw).map_err(serde::de::Error::custom)
    }
}

/// Resolve an augmentation group wire code, for envelope validation.
#[must_use]
pub fn augmentation_group_by_code(code: u16) -> Option<AugmentationGroup> {
    AugmentationGroup::from_wire_code(code)
}

/// Maximum allowed string length for group names (shared with the id bound).
pub const MAX_GROUP_NAME_LEN: usize = MAX_LAYER_ID_LEN;

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::sem::{EvidenceKind, Group, GroupCode};

    fn hint_fact() -> AugmentationFact {
        AugmentationFact {
            version: AUGMENTATION_SCHEMA_VERSION,
            group: AugmentationGroup::NavQuicknavHint,
            source_class: SourceClass::Inferred,
            trust: TrustTier::T3Untrusted,
            p_milli: 900,
            ttl_ms: None,
            anchor: Some(77),
            value: AugmentationValue::nav_hint(NavHintPayload {
                class_code: 14,
                priority_milli: 800,
                confidence_milli: 950,
            }),
        }
    }

    fn annotation_fact() -> AugmentationFact {
        AugmentationFact {
            version: AUGMENTATION_SCHEMA_VERSION,
            group: AugmentationGroup::ContentDescriptionAnnotation,
            source_class: SourceClass::Annotation,
            trust: TrustTier::T2FirstParty,
            p_milli: 960,
            ttl_ms: Some(60_000),
            anchor: Some(1),
            value: AugmentationValue::annotation("A short additional description."),
        }
    }

    #[test]
    fn group_codes_continue_the_model_registry_append_only() {
        validate_registry().unwrap();
        let last_group = Group::ALL
            .iter()
            .map(|g| u16::from(g.code()))
            .max()
            .unwrap();
        let last_evidence = EvidenceKind::ALL.iter().map(|k| k.code()).max().unwrap();
        assert_eq!(last_group, 25);
        assert_eq!(last_evidence, 0x8008);
        assert_eq!(AugmentationGroup::NavQuicknavHint.wire_code(), 0x8007);
        assert_eq!(AugmentationGroup::NavLandmarkHint.wire_code(), 0x8008);
        assert_eq!(
            AugmentationGroup::ContentDescriptionAnnotation.wire_code(),
            24
        );
        assert_eq!(AugmentationGroup::ContentImageAltAnnotation.wire_code(), 25);
        for group in AugmentationGroup::ALL {
            assert_eq!(
                AugmentationGroup::from_wire_code(group.wire_code()),
                Some(group)
            );
            assert_eq!(AugmentationGroup::from_name(group.name()), Some(group));
            assert_eq!(group.is_evidence(), group.wire_code() & EVIDENCE_BIT != 0);
            let code = GroupCode(group.wire_code());
            assert!(code.is_registered(), "{group:?}");
            match group.class() {
                AugmentationClass::Evidence => {
                    assert!(code.is_evidence());
                    assert_eq!(
                        code.classify(),
                        gorca_model::sem::GroupClass::Evidence(
                            EvidenceKind::from_code(group.wire_code()).expect("evidence kind")
                        )
                    );
                    assert_eq!(
                        EvidenceKind::from_code(group.wire_code())
                            .expect("evidence kind")
                            .name(),
                        group.name()
                    );
                }
                AugmentationClass::Annotation => {
                    assert!(!code.is_evidence());
                    let gorca_model::sem::GroupClass::Semantic(model_group) = code.classify()
                    else {
                        panic!("annotation group must be a semantic model group");
                    };
                    assert_eq!(model_group.name(), group.name());
                    assert!(model_group.is_primary_only());
                }
            }
            assert!(!group.overrides_observed());
            assert!(!group.used_for_text_view());
            assert!(group.name().len() <= MAX_GROUP_NAME_LEN);
        }
    }

    #[test]
    fn append_only_rejects_removal_reorder_and_bad_append() {
        assert_eq!(validate_registry(), Ok(()));
        assert_eq!(check_append_only(&[], &AugmentationGroup::ALL), Ok(()));
        assert_eq!(
            check_append_only(&AugmentationGroup::ALL[..2], &AugmentationGroup::ALL),
            Ok(())
        );
        assert!(matches!(
            check_append_only(&AugmentationGroup::ALL, &AugmentationGroup::ALL[..3]),
            Err(LayerError::AppendOnlyViolation(_))
        ));
        let reordered = [
            AugmentationGroup::NavLandmarkHint,
            AugmentationGroup::NavQuicknavHint,
        ];
        assert!(matches!(
            check_append_only(&AugmentationGroup::ALL[..2], &reordered),
            Err(LayerError::AppendOnlyViolation(_))
        ));
        let reassigned = [
            AugmentationGroup::ContentDescriptionAnnotation,
            AugmentationGroup::NavQuicknavHint,
        ];
        assert!(matches!(
            check_append_only(&AugmentationGroup::ALL[..1], &reassigned),
            Err(LayerError::AppendOnlyViolation(_))
        ));
    }

    #[test]
    fn hints_and_annotations_roundtrip_and_validate() {
        for fact in [hint_fact(), annotation_fact()] {
            fact.validate().unwrap();
            let json = serde_json::to_string(&fact).unwrap();
            let back: AugmentationFact = serde_json::from_str(&json).unwrap();
            assert_eq!(back, fact);
        }
        assert_eq!(hint_fact().resolved_ttl_ms(), DEFAULT_AUGMENTATION_TTL_MS);
        assert_eq!(annotation_fact().resolved_ttl_ms(), 60_000);
        assert_eq!(hint_fact().confidence_class(), ConfClass::Probable);
    }

    #[test]
    fn plugin_cannot_assert_observed_or_over_cap_confidence() {
        let mut primary = hint_fact();
        primary.source_class = SourceClass::Primary;
        assert!(primary.validate().is_err());
        let mut secondary = hint_fact();
        secondary.source_class = SourceClass::Secondary;
        assert!(secondary.validate().is_err());
        let mut annotation_inferred = annotation_fact();
        annotation_inferred.source_class = SourceClass::Inferred;
        assert!(annotation_inferred.validate().is_err());
        let mut core_trust = hint_fact();
        core_trust.trust = TrustTier::T0Core;
        assert!(core_trust.validate().is_err());
        let mut too_confident = hint_fact();
        too_confident.p_milli = 970;
        assert!(too_confident.validate().is_err());
        let mut possible = hint_fact();
        possible.p_milli = 800;
        possible.validate().unwrap();
        let mut t2_high = hint_fact();
        t2_high.trust = TrustTier::T2FirstParty;
        t2_high.p_milli = 990;
        t2_high.validate().unwrap();
    }

    #[test]
    fn payload_shape_must_match_group_class_and_bounds() {
        let mut wrong = hint_fact();
        wrong.value = AugmentationValue::annotation("not a hint");
        assert!(wrong.validate().is_err());
        let mut wrong = annotation_fact();
        wrong.value = AugmentationValue::nav_hint(NavHintPayload {
            class_code: 1,
            priority_milli: 1,
            confidence_milli: 1,
        });
        assert!(wrong.validate().is_err());
        let mut empty = annotation_fact();
        empty.value = AugmentationValue::annotation("");
        assert!(empty.validate().is_err());
        let mut too_long = annotation_fact();
        too_long.value = AugmentationValue::annotation("x".repeat(MAX_ANNOTATION_BYTES + 1));
        assert!(too_long.validate().is_err());
        let mut control = annotation_fact();
        control.value = AugmentationValue::annotation("bad\0text");
        assert!(control.validate().is_err());
        let mut bad_hint = hint_fact();
        bad_hint.value = AugmentationValue::nav_hint(NavHintPayload {
            class_code: 1,
            priority_milli: 1001,
            confidence_milli: 1,
        });
        assert!(bad_hint.validate().is_err());
        let mut bad_ttl = hint_fact();
        bad_ttl.ttl_ms = Some(0);
        assert!(bad_ttl.validate().is_err());
        let mut bad_version = hint_fact();
        bad_version.version = 2;
        assert!(matches!(
            bad_version.validate(),
            Err(LayerError::UnsupportedVersion { .. })
        ));
    }

    #[test]
    fn malformed_json_is_rejected_on_deserialize() {
        let json = serde_json::to_string(&hint_fact()).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("role".to_owned(), serde_json::Value::from(28));
        assert!(serde_json::from_str::<AugmentationFact>(&value.to_string()).is_err());
        let mut bad = hint_fact();
        bad.source_class = SourceClass::Primary;
        let bad_json = serde_json::to_string(&bad).unwrap();
        assert!(serde_json::from_str::<AugmentationFact>(&bad_json).is_err());
    }
}
