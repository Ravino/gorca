// SPDX-License-Identifier: GPL-3.0-or-later
//! Contract identifiers, frozen version tags and the contract registry (ADR-0039 §2,
//! §3.1, §3.3).
//!
//! Version ids are frozen: a mathematical or wire change bumps the version (for example
//! `gorca.exp.v1` to `gorca.exp.v2`) and adds a calibration/golden fixture. Decoding a contract
//! version validates it against this registry and fails closed on an unknown id/version.

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::error::LayerError;

/// Contract families of the layered pipeline (ADR-0039 §3.1, §3.3).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractId {
    Fact,
    Intent,
    Graph,
    Content,
    Field,
    Exp,
    Map,
    Weights,
    Pres,
    Output,
    Layer,
}

impl ContractId {
    /// Every contract id in canonical order (bit positions of `ContractSet`).
    pub const ALL: [ContractId; 11] = [
        ContractId::Fact,
        ContractId::Intent,
        ContractId::Graph,
        ContractId::Content,
        ContractId::Field,
        ContractId::Exp,
        ContractId::Map,
        ContractId::Weights,
        ContractId::Pres,
        ContractId::Output,
        ContractId::Layer,
    ];

    /// Canonical index (0..11), used as the `ContractSet` bit.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            ContractId::Fact => 0,
            ContractId::Intent => 1,
            ContractId::Graph => 2,
            ContractId::Content => 3,
            ContractId::Field => 4,
            ContractId::Exp => 5,
            ContractId::Map => 6,
            ContractId::Weights => 7,
            ContractId::Pres => 8,
            ContractId::Output => 9,
            ContractId::Layer => 10,
        }
    }

    /// Stable diagnostic key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            ContractId::Fact => "fact",
            ContractId::Intent => "intent",
            ContractId::Graph => "graph",
            ContractId::Content => "content",
            ContractId::Field => "field",
            ContractId::Exp => "exp",
            ContractId::Map => "map",
            ContractId::Weights => "weights",
            ContractId::Pres => "pres",
            ContractId::Output => "output",
            ContractId::Layer => "layer",
        }
    }
}

/// A contract id and its frozen version string, for example `fact` / `gorca.fact.v1`.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ContractVersion {
    pub id: ContractId,
    pub version: Cow<'static, str>,
}

impl ContractVersion {
    /// Build a version row.
    #[must_use]
    pub const fn new(id: ContractId, version: &'static str) -> Self {
        Self {
            id,
            version: Cow::Borrowed(version),
        }
    }

    /// Check that `(id, version)` is a row in [`CONTRACT_TABLE`].
    ///
    /// # Errors
    /// Returns [`LayerError::UnknownContractVersion`] for an unregistered pair.
    pub fn validate(&self) -> Result<(), LayerError> {
        if CONTRACT_TABLE
            .iter()
            .any(|row| row.id == self.id && row.version == self.version)
        {
            Ok(())
        } else {
            Err(LayerError::UnknownContractVersion {
                id: self.id,
                version: self.version.to_string(),
            })
        }
    }

    /// Boolean form of [`ContractVersion::validate`].
    #[must_use]
    pub fn is_known(&self) -> bool {
        self.validate().is_ok()
    }
}

impl fmt::Display for ContractVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.id.key(), self.version)
    }
}

#[derive(Serialize)]
struct ContractVersionOut<'a> {
    id: ContractId,
    version: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractVersionIn {
    id: ContractId,
    version: String,
}

impl Serialize for ContractVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let out = ContractVersionOut {
            id: self.id,
            version: self.version.as_ref(),
        };
        out.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ContractVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = ContractVersionIn::deserialize(deserializer)?;
        let out = ContractVersion {
            id: raw.id,
            version: Cow::Owned(raw.version),
        };
        out.validate().map_err(de::Error::custom)?;
        Ok(out)
    }
}

// Frozen and new contract version rows (ADR-0039 §2 item 3, §3.1).
/// `gorca.fact.v1` (ADR-0024, unchanged).
pub const FACT_V1: ContractVersion = ContractVersion::new(ContractId::Fact, "gorca.fact.v1");
/// `gorca.intent.v1` (new in 0.8.0).
pub const INTENT_V1: ContractVersion = ContractVersion::new(ContractId::Intent, "gorca.intent.v1");
/// `gorca.gv.v1` (ADR-0035, unchanged).
pub const GRAPH_V1: ContractVersion = ContractVersion::new(ContractId::Graph, "gorca.gv.v1");
/// `gorca.content.v1` (ADR-0037, unchanged).
pub const CONTENT_V1: ContractVersion =
    ContractVersion::new(ContractId::Content, "gorca.content.v1");
/// `gist.v1` deterministic extractive gist helper (ADR-0039 §6, 0.9c).
pub const GIST_V1: ContractVersion = ContractVersion::new(ContractId::Content, "gist.v1");
/// `hierarchy.v1` deterministic Louvain/structural community helper (ADR-0039 §6, 0.9c).
pub const HIERARCHY_V1: ContractVersion = ContractVersion::new(ContractId::Content, "hierarchy.v1");
/// `similarity.v3` calibrated learned-content table (ADR-0039 §6.1).
pub const SIMILARITY_V3: ContractVersion =
    ContractVersion::new(ContractId::Content, "similarity.v3");
/// `similarity.v4` calibrated learned-v2 (attention/enrichment) table (0.9c).
pub const SIMILARITY_V4: ContractVersion =
    ContractVersion::new(ContractId::Content, "similarity.v4");
/// `learned.v1` learned projection/fusion/enrichment operators (ADR-0039 §6.1).
pub const LEARNED_V1: ContractVersion = ContractVersion::new(ContractId::Content, "learned.v1");
/// `learned.v2` learned attention/enrichment operators (0.9c).
pub const LEARNED_V2: ContractVersion = ContractVersion::new(ContractId::Content, "learned.v2");
/// `gorca.field.v1` (ADR-0036, unchanged).
pub const FIELD_V1: ContractVersion = ContractVersion::new(ContractId::Field, "gorca.field.v1");
/// `gorca.exp.v1` (heuristics; ADR-0039 §4.2).
pub const EXP_V1: ContractVersion = ContractVersion::new(ContractId::Exp, "gorca.exp.v1");
/// `gorca.exp.v2` (model; ADR-0039 §4.3).
pub const EXP_V2: ContractVersion = ContractVersion::new(ContractId::Exp, "gorca.exp.v2");
/// `gorca.map.v1` (SOM map surface; ADR-0039 §5).
pub const MAP_V1: ContractVersion = ContractVersion::new(ContractId::Map, "gorca.map.v1");
/// `gorca.weights.v1` (weight pack; ADR-0039 §6.2).
pub const WEIGHTS_V1: ContractVersion =
    ContractVersion::new(ContractId::Weights, "gorca.weights.v1");
/// `gorca.weights.v2` (attention/enrichment pack; 0.9c).
pub const WEIGHTS_V2: ContractVersion =
    ContractVersion::new(ContractId::Weights, "gorca.weights.v2");
/// `gorca.pres.v1` (presentation/chooser; ADR-0039 §3.1).
pub const PRES_V1: ContractVersion = ContractVersion::new(ContractId::Pres, "gorca.pres.v1");
/// `gorca.output.v1` (output intent; ADR-0039 §3.1).
pub const OUTPUT_V1: ContractVersion = ContractVersion::new(ContractId::Output, "gorca.output.v1");
/// `gorca.layer.v1` (this crate's contract).
pub const LAYER_V1: ContractVersion = ContractVersion::new(ContractId::Layer, "gorca.layer.v1");

/// Every registered contract version row, sorted by contract id then version.
pub const CONTRACT_TABLE: &[ContractVersion] = &[
    FACT_V1,
    INTENT_V1,
    GRAPH_V1,
    GIST_V1,
    CONTENT_V1,
    HIERARCHY_V1,
    LEARNED_V1,
    LEARNED_V2,
    SIMILARITY_V3,
    SIMILARITY_V4,
    FIELD_V1,
    EXP_V1,
    EXP_V2,
    MAP_V1,
    WEIGHTS_V1,
    WEIGHTS_V2,
    PRES_V1,
    OUTPUT_V1,
    LAYER_V1,
];

/// Frozen table/format version ids that must not change silently (ADR-0039 §2 item 3).
pub const FUSION_TABLE_VERSION: &str = "fusion.v1";
pub const SIMILARITY_TABLE_VERSION: &str = "similarity.v2";
pub const SIMILARITY_V3_TABLE_VERSION: &str = "similarity.v3";
pub const SIMILARITY_V4_TABLE_VERSION: &str = "similarity.v4";
pub const LEARNED_TABLE_VERSION: &str = "learned.v1";
pub const LEARNED_V2_TABLE_VERSION: &str = "learned.v2";
pub const ENRICH_TABLE_VERSION: &str = "enrich.v1";
pub const RELATED_TABLE_VERSION: &str = "related.v2";
pub const GIST_TABLE_VERSION: &str = "gist.v1";
pub const HIERARCHY_TABLE_VERSION: &str = "hierarchy.v1";
/// All frozen table versions currently in force.
pub const FROZEN_TABLE_VERSIONS: [&str; 10] = [
    FUSION_TABLE_VERSION,
    SIMILARITY_TABLE_VERSION,
    SIMILARITY_V3_TABLE_VERSION,
    SIMILARITY_V4_TABLE_VERSION,
    LEARNED_TABLE_VERSION,
    LEARNED_V2_TABLE_VERSION,
    ENRICH_TABLE_VERSION,
    RELATED_TABLE_VERSION,
    GIST_TABLE_VERSION,
    HIERARCHY_TABLE_VERSION,
];

/// Contract version of the layer contract crate itself.
pub const CONTRACT_VERSION: ContractVersion = LAYER_V1;

/// Known contract versions of one id (one row for most ids, two for [`ContractId::Exp`]).
pub fn known_versions(id: ContractId) -> impl Iterator<Item = &'static ContractVersion> {
    CONTRACT_TABLE.iter().filter(move |row| row.id == id)
}

/// True when `(id, version)` is a registered contract version.
#[must_use]
pub fn is_known_contract(id: ContractId, version: &str) -> bool {
    CONTRACT_TABLE
        .iter()
        .any(|row| row.id == id && row.version == version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_table_is_complete_unique_and_sorted() {
        for id in ContractId::ALL {
            assert!(
                CONTRACT_TABLE.iter().any(|row| row.id == id),
                "missing contract id {id:?}"
            );
        }
        assert_eq!(
            CONTRACT_TABLE
                .iter()
                .filter(|row| row.id == ContractId::Exp)
                .count(),
            2
        );
        for (i, row) in CONTRACT_TABLE.iter().enumerate() {
            assert_eq!(row.validate(), Ok(()), "{row}");
            if let Some(prev) = i.checked_sub(1).and_then(|p| CONTRACT_TABLE.get(p)) {
                assert!(prev < row, "table must be strictly sorted: {prev} vs {row}");
            }
        }
        for row in CONTRACT_TABLE {
            assert!(is_known_contract(row.id, &row.version));
        }
        let mut ids: Vec<u8> = ContractId::ALL.iter().map(|c| c.index()).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..11).collect::<Vec<_>>());
    }

    #[test]
    fn frozen_versions_match_the_adr() {
        assert_eq!(FACT_V1.version, "gorca.fact.v1");
        assert_eq!(INTENT_V1.version, "gorca.intent.v1");
        assert_eq!(GRAPH_V1.version, "gorca.gv.v1");
        assert_eq!(CONTENT_V1.version, "gorca.content.v1");
        assert_eq!(LEARNED_V1.version, "learned.v1");
        assert_eq!(LEARNED_V2.version, "learned.v2");
        assert_eq!(SIMILARITY_V3.version, "similarity.v3");
        assert_eq!(SIMILARITY_V4.version, "similarity.v4");
        assert_eq!(GIST_V1.version, "gist.v1");
        assert_eq!(HIERARCHY_V1.version, "hierarchy.v1");
        assert_eq!(WEIGHTS_V2.version, "gorca.weights.v2");
        for row in [GIST_V1, HIERARCHY_V1, LEARNED_V2, SIMILARITY_V4, WEIGHTS_V2] {
            assert!(row.is_known(), "{row} must be registered");
        }
        assert!(LEARNED_V1.is_known());
        assert!(SIMILARITY_V3.is_known());
        assert_eq!(FIELD_V1.version, "gorca.field.v1");
        assert_eq!(EXP_V1.version, "gorca.exp.v1");
        assert_eq!(EXP_V2.version, "gorca.exp.v2");
        assert_eq!(MAP_V1.version, "gorca.map.v1");
        assert_eq!(WEIGHTS_V1.version, "gorca.weights.v1");
        assert_eq!(PRES_V1.version, "gorca.pres.v1");
        assert_eq!(OUTPUT_V1.version, "gorca.output.v1");
        assert_eq!(LAYER_V1.version, "gorca.layer.v1");
        assert_eq!(
            FROZEN_TABLE_VERSIONS,
            [
                "fusion.v1",
                "similarity.v2",
                "similarity.v3",
                "similarity.v4",
                "learned.v1",
                "learned.v2",
                "enrich.v1",
                "related.v2",
                "gist.v1",
                "hierarchy.v1"
            ]
        );
        // Names of the 0.9 contract rows match the emitted content/weights constants.
        for name in [
            "similarity.v4",
            "learned.v2",
            "gorca.weights.v2",
            "gist.v1",
            "hierarchy.v1",
        ] {
            assert!(
                CONTRACT_TABLE.iter().any(|row| row.version == name),
                "missing 0.9 contract row {name}"
            );
        }
    }

    #[test]
    fn version_json_roundtrip_and_validation() {
        for row in CONTRACT_TABLE {
            let json = serde_json::to_string(row).unwrap();
            let back: ContractVersion = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, row);
        }
        let bad_version = r#"{"id":"fact","version":"gorca.fact.v999"}"#;
        let err = serde_json::from_str::<ContractVersion>(bad_version).unwrap_err();
        assert!(
            err.to_string().contains("unsupported contract version"),
            "{err}"
        );
        let bad_id = r#"{"id":"bogus","version":"gorca.fact.v1"}"#;
        assert!(serde_json::from_str::<ContractVersion>(bad_id).is_err());
        let unknown_field = r#"{"id":"fact","version":"gorca.fact.v1","extra":true}"#;
        assert!(serde_json::from_str::<ContractVersion>(unknown_field).is_err());
        let missing = r#"{"id":"fact"}"#;
        assert!(serde_json::from_str::<ContractVersion>(missing).is_err());
        let exp_v2: ContractVersion =
            serde_json::from_str(r#"{"id":"exp","version":"gorca.exp.v2"}"#).unwrap();
        assert_eq!(exp_v2, EXP_V2);
    }

    #[test]
    fn unknown_contract_version_is_rejected_by_validate() {
        let bad = ContractVersion {
            id: ContractId::Fact,
            version: Cow::Borrowed("gorca.fact.v2"),
        };
        assert!(matches!(
            bad.validate(),
            Err(LayerError::UnknownContractVersion { .. })
        ));
        assert!(!bad.is_known());
        assert_eq!(
            known_versions(ContractId::Exp)
                .map(|r| r.version.as_ref())
                .collect::<Vec<_>>(),
            vec!["gorca.exp.v1", "gorca.exp.v2"]
        );
        assert_eq!(
            known_versions(ContractId::Weights)
                .map(|r| r.version.as_ref())
                .collect::<Vec<_>>(),
            vec!["gorca.weights.v1", "gorca.weights.v2"]
        );
        assert_eq!(
            known_versions(ContractId::Content)
                .map(|r| r.version.as_ref())
                .collect::<Vec<_>>(),
            vec![
                "gist.v1",
                "gorca.content.v1",
                "hierarchy.v1",
                "learned.v1",
                "learned.v2",
                "similarity.v3",
                "similarity.v4"
            ]
        );
    }
}
