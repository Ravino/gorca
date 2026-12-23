// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure schema-12 `[experimental]` flag and effective-rule types (ADR-0039 §7).
//!
//! All flags are off by default, safe mode forces every experimental key false, and the
//! effective rules are computed in one place. Runtime wiring, file parsing and migrations live
//! in the 0.8e config slice; this module only fixes the contract.

use serde::{Deserialize, Serialize};

use crate::bounds::CONFIG_SCHEMA_V12;

/// Schema version introduced by ADR-0039.
pub const SCHEMA_VERSION: u32 = CONFIG_SCHEMA_V12;

/// All `[experimental]` keys (existing and schema 12 additions), every one default `false`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExperimentalFlags {
    // Existing keys (unchanged effective rules apart from safe mode).
    pub representation: bool,
    pub related: bool,
    pub summaries: bool,
    pub map_surface: bool,
    pub semantic_graph: bool,
    pub semantic_alternative: bool,
    // Schema 12 additions.
    pub experience: bool,
    pub experience_heuristics: bool,
    pub experience_model: bool,
    pub experience_map: bool,
    pub learned_weights: bool,
}

impl ExperimentalFlags {
    /// All flags false.
    pub const OFF: Self = Self {
        representation: false,
        related: false,
        summaries: false,
        map_surface: false,
        semantic_graph: false,
        semantic_alternative: false,
        experience: false,
        experience_heuristics: false,
        experience_model: false,
        experience_map: false,
        learned_weights: false,
    };

    /// All flags true (for tests and config-check exercise).
    pub const ALL_ON: Self = Self {
        representation: true,
        related: true,
        summaries: true,
        map_surface: true,
        semantic_graph: true,
        semantic_alternative: true,
        experience: true,
        experience_heuristics: true,
        experience_model: true,
        experience_map: true,
        learned_weights: true,
    };

    /// Compute the effective rules centrally (ADR-0039 §7). Safe mode forces every
    /// `[experimental]` key false; a child experience key is effective only with its parent;
    /// the content map needs representation and semantic graph; learned weights need the
    /// semantic graph and a verified pack.
    #[must_use]
    pub fn effective(&self, safe_mode: bool, verified_weight_pack: bool) -> EffectiveFlags {
        if safe_mode {
            return EffectiveFlags::default();
        }
        let experience = self.experience;
        EffectiveFlags {
            representation: self.representation,
            related: self.related,
            summaries: self.summaries,
            map_surface: self.representation && self.semantic_graph && self.map_surface,
            semantic_graph: self.semantic_graph,
            semantic_alternative: self.semantic_alternative,
            experience,
            experience_heuristics: experience && self.experience_heuristics,
            experience_model: experience && self.experience_model,
            experience_map: experience && self.experience_map,
            learned_weights: self.semantic_graph && self.learned_weights && verified_weight_pack,
        }
    }

    /// Config-check warnings in deterministic order (never fatal for startup).
    #[must_use]
    pub fn warnings(&self, verified_weight_pack: bool) -> Vec<ConfigWarning> {
        let mut out = Vec::new();
        if self.experience_heuristics && !self.experience {
            out.push(ConfigWarning::ChildWithoutParent(
                ExperimentalKey::ExperienceHeuristics,
            ));
        }
        if self.experience_model && !self.experience {
            out.push(ConfigWarning::ChildWithoutParent(
                ExperimentalKey::ExperienceModel,
            ));
        }
        if self.experience_map && !self.experience {
            out.push(ConfigWarning::ChildWithoutParent(
                ExperimentalKey::ExperienceMap,
            ));
        }
        if self.map_surface && !(self.representation && self.semantic_graph) {
            out.push(ConfigWarning::MapSurfaceWithoutPrerequisites);
        }
        if self.learned_weights && !self.semantic_graph {
            out.push(ConfigWarning::LearnedWeightsWithoutSemanticGraph);
        }
        if self.learned_weights && !verified_weight_pack {
            out.push(ConfigWarning::LearnedWeightsWithoutVerifiedPack);
        }
        out
    }
}

/// Effective experimental flags, with every dependency and safe mode already applied.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EffectiveFlags {
    pub representation: bool,
    pub related: bool,
    pub summaries: bool,
    pub map_surface: bool,
    pub semantic_graph: bool,
    pub semantic_alternative: bool,
    pub experience: bool,
    pub experience_heuristics: bool,
    pub experience_model: bool,
    pub experience_map: bool,
    pub learned_weights: bool,
}

impl EffectiveFlags {
    /// True when every experimental feature is off (the default and safe-mode state).
    #[must_use]
    pub fn all_off(&self) -> bool {
        *self == Self::default()
    }
}

/// Experimental key named by a config warning.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentalKey {
    ExperienceHeuristics,
    ExperienceModel,
    ExperienceMap,
    MapSurface,
    LearnedWeights,
}

/// Non-fatal config-check warning (messages are resolved by the 0.8e catalog, not here).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigWarning {
    ChildWithoutParent(ExperimentalKey),
    MapSurfaceWithoutPrerequisites,
    LearnedWeightsWithoutSemanticGraph,
    LearnedWeightsWithoutVerifiedPack,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_off_and_json_rejects_unknown_keys() {
        let flags = ExperimentalFlags::default();
        assert_eq!(flags, ExperimentalFlags::OFF);
        assert!(flags.effective(false, true).all_off());
        let json = serde_json::to_string(&flags).unwrap();
        assert_eq!(
            serde_json::from_str::<ExperimentalFlags>(&json).unwrap(),
            flags
        );
        assert!(serde_json::from_str::<ExperimentalFlags>(r#"{"bogus":true}"#).is_err());
        let partial = serde_json::from_str::<ExperimentalFlags>(r#"{"experience":true}"#).unwrap();
        assert!(partial.experience);
        assert!(!partial.experience_heuristics);
        assert_eq!(SCHEMA_VERSION, 12);
    }

    #[test]
    fn effective_rules_follow_the_adr_table() {
        let all = ExperimentalFlags::ALL_ON;
        let eff = all.effective(false, true);
        assert!(eff.representation && eff.semantic_graph && eff.map_surface);
        assert!(
            eff.experience
                && eff.experience_heuristics
                && eff.experience_model
                && eff.experience_map
        );
        assert!(eff.learned_weights);

        // Children need the experience master.
        let mut no_parent = all.clone();
        no_parent.experience = false;
        let eff = no_parent.effective(false, true);
        assert!(!eff.experience);
        assert!(!eff.experience_heuristics);
        assert!(!eff.experience_model);
        assert!(!eff.experience_map);

        // Content map needs representation and semantic graph.
        let mut no_rep = all.clone();
        no_rep.representation = false;
        assert!(!no_rep.effective(false, true).map_surface);
        let mut no_sem = all.clone();
        no_sem.semantic_graph = false;
        let eff = no_sem.effective(false, true);
        assert!(!eff.map_surface);
        assert!(!eff.learned_weights);

        // Learned weights need a verified pack.
        assert!(!all.effective(false, false).learned_weights);

        // Safe mode forces everything off regardless of flags and pack.
        let safe = all.effective(true, true);
        assert!(safe.all_off());
        assert!(!all.effective(true, true).representation);
    }

    #[test]
    fn warnings_are_deterministic_and_non_fatal() {
        assert!(ExperimentalFlags::OFF.warnings(false).is_empty());
        let flags = ExperimentalFlags {
            experience_heuristics: true,
            experience_model: true,
            experience_map: true,
            map_surface: true,
            learned_weights: true,
            ..ExperimentalFlags::OFF
        };
        assert_eq!(
            flags.warnings(false),
            vec![
                ConfigWarning::ChildWithoutParent(ExperimentalKey::ExperienceHeuristics),
                ConfigWarning::ChildWithoutParent(ExperimentalKey::ExperienceModel),
                ConfigWarning::ChildWithoutParent(ExperimentalKey::ExperienceMap),
                ConfigWarning::MapSurfaceWithoutPrerequisites,
                ConfigWarning::LearnedWeightsWithoutSemanticGraph,
                ConfigWarning::LearnedWeightsWithoutVerifiedPack,
            ]
        );
        let flags = ExperimentalFlags {
            representation: true,
            semantic_graph: true,
            map_surface: true,
            learned_weights: true,
            experience: true,
            experience_heuristics: true,
            ..ExperimentalFlags::OFF
        };
        assert_eq!(flags.warnings(true), Vec::<ConfigWarning>::new());
        assert_eq!(
            flags.warnings(false),
            vec![ConfigWarning::LearnedWeightsWithoutVerifiedPack]
        );
        let json = serde_json::to_string(&ConfigWarning::ChildWithoutParent(
            ExperimentalKey::ExperienceModel,
        ))
        .unwrap();
        assert_eq!(
            serde_json::from_str::<ConfigWarning>(&json).unwrap(),
            ConfigWarning::ChildWithoutParent(ExperimentalKey::ExperienceModel)
        );
    }
}
