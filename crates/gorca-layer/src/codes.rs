// SPDX-License-Identifier: GPL-3.0-or-later
//! Wire mirrors of the ADR-0024 registry codes used by the layer envelopes.
//!
//! The source of truth is `gorca-model::sem`; these copies exist so the layer contract crate
//! can serialise envelopes with serde and validate wire values fail-closed. The conversions
//! and tests keep the numeric codes identical to the model registry; codes are append-only.

use gorca_model::sem as model;
use serde::{Deserialize, Serialize};

/// Source class of a fact (ADR-0024 §2.1). Mirrors `gorca_model::sem::SourceClass`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    Primary,
    Secondary,
    Inferred,
    Annotation,
}

impl SourceClass {
    /// Every registered class in code order.
    pub const ALL: [SourceClass; 4] = [
        SourceClass::Primary,
        SourceClass::Secondary,
        SourceClass::Inferred,
        SourceClass::Annotation,
    ];

    /// The ADR-0024 wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self.to_model().code()
    }

    /// Decode a wire code; `None` for an unregistered code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match model::SourceClass::from_code(code) {
            Some(model::SourceClass::Primary) => Some(SourceClass::Primary),
            Some(model::SourceClass::Secondary) => Some(SourceClass::Secondary),
            Some(model::SourceClass::Inferred) => Some(SourceClass::Inferred),
            Some(model::SourceClass::Annotation) => Some(SourceClass::Annotation),
            None => None,
        }
    }

    /// Convert to the model type.
    #[must_use]
    pub const fn to_model(self) -> model::SourceClass {
        match self {
            SourceClass::Primary => model::SourceClass::Primary,
            SourceClass::Secondary => model::SourceClass::Secondary,
            SourceClass::Inferred => model::SourceClass::Inferred,
            SourceClass::Annotation => model::SourceClass::Annotation,
        }
    }

    /// Convert from the model type.
    #[must_use]
    pub const fn from_model(value: model::SourceClass) -> Self {
        match value {
            model::SourceClass::Primary => SourceClass::Primary,
            model::SourceClass::Secondary => SourceClass::Secondary,
            model::SourceClass::Inferred => SourceClass::Inferred,
            model::SourceClass::Annotation => SourceClass::Annotation,
        }
    }
}

/// Trust tier of an envelope origin. Mirrors `gorca_model::sem::TrustTier`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum TrustTier {
    #[serde(rename = "t0")]
    T0Core,
    #[serde(rename = "t1")]
    T1Platform,
    #[serde(rename = "t2")]
    T2FirstParty,
    #[serde(rename = "t3")]
    T3Untrusted,
}

impl TrustTier {
    /// Every tier in trust order (most trusted first).
    pub const ALL: [TrustTier; 4] = [
        TrustTier::T0Core,
        TrustTier::T1Platform,
        TrustTier::T2FirstParty,
        TrustTier::T3Untrusted,
    ];

    /// The ADR-0024 wire code (lower is more trusted).
    #[must_use]
    pub const fn code(self) -> u8 {
        self.to_model().code()
    }

    /// Decode a wire code; `None` for an unregistered code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match model::TrustTier::from_code(code) {
            Some(model::TrustTier::T0Core) => Some(TrustTier::T0Core),
            Some(model::TrustTier::T1Platform) => Some(TrustTier::T1Platform),
            Some(model::TrustTier::T2FirstParty) => Some(TrustTier::T2FirstParty),
            Some(model::TrustTier::T3Untrusted) => Some(TrustTier::T3Untrusted),
            None => None,
        }
    }

    /// Convert to the model type.
    #[must_use]
    pub const fn to_model(self) -> model::TrustTier {
        match self {
            TrustTier::T0Core => model::TrustTier::T0Core,
            TrustTier::T1Platform => model::TrustTier::T1Platform,
            TrustTier::T2FirstParty => model::TrustTier::T2FirstParty,
            TrustTier::T3Untrusted => model::TrustTier::T3Untrusted,
        }
    }

    /// Convert from the model type.
    #[must_use]
    pub const fn from_model(value: model::TrustTier) -> Self {
        match value {
            model::TrustTier::T0Core => TrustTier::T0Core,
            model::TrustTier::T1Platform => TrustTier::T1Platform,
            model::TrustTier::T2FirstParty => TrustTier::T2FirstParty,
            model::TrustTier::T3Untrusted => TrustTier::T3Untrusted,
        }
    }
}

/// Confidence class. Mirrors `gorca_model::sem::ConfClass`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfClass {
    Asserted,
    High,
    Probable,
    Possible,
}

impl ConfClass {
    /// Every class from most to least certain.
    pub const ALL: [ConfClass; 4] = [
        ConfClass::Asserted,
        ConfClass::High,
        ConfClass::Probable,
        ConfClass::Possible,
    ];

    /// The ADR-0024 wire code (lower is more certain).
    #[must_use]
    pub const fn code(self) -> u8 {
        self.to_model().code()
    }

    /// Decode a wire code; `None` for an unregistered code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match model::ConfClass::from_code(code) {
            Some(model::ConfClass::Asserted) => Some(ConfClass::Asserted),
            Some(model::ConfClass::High) => Some(ConfClass::High),
            Some(model::ConfClass::Probable) => Some(ConfClass::Probable),
            Some(model::ConfClass::Possible) => Some(ConfClass::Possible),
            None => None,
        }
    }

    /// The class for a calibrated precision estimate, by the model thresholds.
    #[must_use]
    pub const fn from_p_milli(p_milli: u16) -> Self {
        ConfClass::from_model(model::ConfClass::from_p_milli(p_milli))
    }

    /// Convert to the model type.
    #[must_use]
    pub const fn to_model(self) -> model::ConfClass {
        match self {
            ConfClass::Asserted => model::ConfClass::Asserted,
            ConfClass::High => model::ConfClass::High,
            ConfClass::Probable => model::ConfClass::Probable,
            ConfClass::Possible => model::ConfClass::Possible,
        }
    }

    /// Convert from the model type.
    #[must_use]
    pub const fn from_model(value: model::ConfClass) -> Self {
        match value {
            model::ConfClass::Asserted => ConfClass::Asserted,
            model::ConfClass::High => ConfClass::High,
            model::ConfClass::Probable => ConfClass::Probable,
            model::ConfClass::Possible => ConfClass::Possible,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_codes_match_the_model_registry() {
        assert_eq!(SourceClass::ALL.len(), model::SourceClass::ALL.len());
        for code in 0..=u8::MAX {
            match (
                SourceClass::from_code(code),
                model::SourceClass::from_code(code),
            ) {
                (Some(a), Some(b)) => assert_eq!(a.to_model(), b),
                (None, None) => {}
                other => panic!("source class mismatch at {code}: {other:?}"),
            }
        }
        for class in SourceClass::ALL {
            assert_eq!(class.to_model().code(), class.code());
            assert_eq!(SourceClass::from_model(class.to_model()), class);
        }
        for code in 0..=u8::MAX {
            match (
                TrustTier::from_code(code),
                model::TrustTier::from_code(code),
            ) {
                (Some(a), Some(b)) => assert_eq!(a.to_model(), b),
                (None, None) => {}
                other => panic!("trust tier mismatch at {code}: {other:?}"),
            }
        }
        for tier in TrustTier::ALL {
            assert_eq!(tier.to_model().code(), tier.code());
            assert_eq!(TrustTier::from_model(tier.to_model()), tier);
        }
        for code in 0..=u8::MAX {
            match (
                ConfClass::from_code(code),
                model::ConfClass::from_code(code),
            ) {
                (Some(a), Some(b)) => assert_eq!(a.to_model(), b),
                (None, None) => {}
                other => panic!("confidence class mismatch at {code}: {other:?}"),
            }
        }
        for class in ConfClass::ALL {
            assert_eq!(class.to_model().code(), class.code());
            assert_eq!(ConfClass::from_model(class.to_model()), class);
        }
        assert_eq!(ConfClass::from_p_milli(1000), ConfClass::High);
        assert_eq!(ConfClass::from_p_milli(960), ConfClass::Probable);
        assert_eq!(ConfClass::from_p_milli(970), ConfClass::High);
        assert_eq!(ConfClass::from_p_milli(940), ConfClass::Probable);
        assert_eq!(ConfClass::from_p_milli(500), ConfClass::Possible);
    }
}
