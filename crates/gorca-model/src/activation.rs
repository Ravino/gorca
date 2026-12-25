// SPDX-License-Identifier: GPL-3.0-or-later
//! Source-neutral activation contract (ADR-0040 section 2.2).
//!
//! A plan states *what* the user asked for ([`ActivateIntent`]); a source fulfils it through
//! its own fixed ladder and reports which mechanism ran. No coordinates, event names or DOM
//! selectors cross this boundary.

use std::sync::Arc;

use crate::vact::{ActionClass, ActivateIntent, VerifySpec};

/// The fixed, audited in-page recipe an `EventDispatch` rung ran (ADR-0040 section 2.4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RecipeId {
    Click,
    DoubleClick,
    ContextMenu,
    Toggle,
    Select,
    Expand,
}

impl RecipeId {
    /// The closed protocol id (wire order, append-only).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            RecipeId::Click => "click",
            RecipeId::DoubleClick => "double_click",
            RecipeId::ContextMenu => "context_menu",
            RecipeId::Toggle => "toggle",
            RecipeId::Select => "select",
            RecipeId::Expand => "expand",
        }
    }

    /// From the closed protocol id.
    #[must_use]
    pub fn parse(s: &str) -> Option<RecipeId> {
        Some(match s {
            "click" => RecipeId::Click,
            "double_click" => RecipeId::DoubleClick,
            "context_menu" => RecipeId::ContextMenu,
            "toggle" => RecipeId::Toggle,
            "select" => RecipeId::Select,
            "expand" => RecipeId::Expand,
            _ => return None,
        })
    }
}

impl ActivateIntent {
    /// The fixed recipe used when the in-page dispatch rung runs this intent.
    #[must_use]
    pub const fn recipe(self) -> RecipeId {
        match self {
            ActivateIntent::Primary => RecipeId::Click,
            ActivateIntent::DoubleClick => RecipeId::DoubleClick,
            ActivateIntent::ContextMenu => RecipeId::ContextMenu,
            ActivateIntent::Toggle => RecipeId::Toggle,
            ActivateIntent::Select => RecipeId::Select,
            ActivateIntent::Expand => RecipeId::Expand,
        }
    }
}

/// A semantic activation request: what, not how (ADR-0040 §2.2).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Activation {
    pub intent: ActivateIntent,
    /// Explicit post-condition; `None` uses the intent's default (ADR-0040 §2.6).
    pub verify: Option<VerifySpec>,
    /// Policy gate for the exact-point rung; never supplied by a plugin.
    pub trusted_only: bool,
    /// Whether the caller holds the plugin `web-events` grant (ADR-0040 §2.5) or is a direct
    /// core activation. L1 bridge dispatch is refused before any bridge call when false.
    pub web_events: bool,
    /// What the user heard before a displaced item was re-announced (`ClickAnnounced` check).
    pub announced_name: Option<Arc<str>>,
}

impl Activation {
    #[must_use]
    pub const fn new(intent: ActivateIntent) -> Self {
        Self {
            intent,
            verify: None,
            trusted_only: false,
            web_events: true,
            announced_name: None,
        }
    }

    #[must_use]
    pub const fn with_verify(intent: ActivateIntent, verify: VerifySpec) -> Self {
        Self {
            intent,
            verify: Some(verify),
            trusted_only: false,
            web_events: true,
            announced_name: None,
        }
    }

    #[must_use]
    pub const fn with_web_events(mut self, allowed: bool) -> Self {
        self.web_events = allowed;
        self
    }

    #[must_use]
    pub fn with_announced_name(mut self, name: Option<Arc<str>>) -> Self {
        self.announced_name = name;
        self
    }
}

/// Which rung of the source's ladder fulfilled an activation (ADR-0040 §2.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ActivationMechanism {
    /// L0: an engine-native action, selected by `Action.GetName(i)`.
    EngineAction { index: u16, name_class: ActionClass },
    /// L1: a fixed, audited in-page event recipe through the Web Bridge.
    EventDispatch { recipe: RecipeId, learned: bool },
    /// L2: a trusted pointer at the bridge's exact point (W-3, reserved off in W-2).
    ExactPoint,
    /// L3: the existing AT-SPI geometry pointer.
    PointerFallback,
}

impl ActivationMechanism {
    /// The content-free audit word (`mech=` in VS-9 lines).
    #[must_use]
    pub const fn audit_name(self) -> &'static str {
        match self {
            ActivationMechanism::EngineAction { .. } => "engine",
            ActivationMechanism::EventDispatch { learned: true, .. } => "learned",
            ActivationMechanism::EventDispatch { learned: false, .. } => "dispatch",
            ActivationMechanism::ExactPoint => "exact",
            ActivationMechanism::PointerFallback => "pointer",
        }
    }
}

/// What a source reports after an activation request.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ActivationOutcome {
    pub mechanism: ActivationMechanism,
    /// The source ran the effect without transport refusal (delivery is not effect).
    pub delivered: bool,
    /// `Some(true/false)` when the source itself verified a post-condition; `None` leaves
    /// verification to the mirror (the common case for `EventDispatch`).
    pub verified: Option<bool>,
}

impl ActivationOutcome {
    #[must_use]
    pub const fn engine(index: u16, name_class: ActionClass) -> Self {
        Self {
            mechanism: ActivationMechanism::EngineAction { index, name_class },
            delivered: true,
            verified: None,
        }
    }

    #[must_use]
    pub const fn dispatched(recipe: RecipeId, delivered: bool) -> Self {
        Self {
            mechanism: ActivationMechanism::EventDispatch {
                recipe,
                learned: false,
            },
            delivered,
            verified: None,
        }
    }
}
