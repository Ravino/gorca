// SPDX-License-Identifier: GPL-3.0-or-later
//! Trust tiers, permissions and system scopes (ADR-0026 §2.7).
//!
//! Everything here is deny-by-default: a plugin holds no permission until the manifest declares
//! it, the tier allows it and (where required) the user consented.

use bitflags::bitflags;

/// Trust tier of a loaded package (ADR-0026 §2.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrustTier {
    /// T2: built from this repository, pinned by sha256.
    FirstParty,
    /// T3 the user explicitly marked trusted.
    TrustedThirdParty,
    /// T3 sideloaded, off until enabled.
    Untrusted,
    /// T3-dev: `--ext-dev DIR`, always T3 rules, trust lasts for the session.
    Dev,
}

impl TrustTier {
    /// True for every tier except first-party.
    #[must_use]
    pub fn is_third_party(self) -> bool {
        match self {
            Self::FirstParty => false,
            Self::TrustedThirdParty | Self::Untrusted | Self::Dev => true,
        }
    }
}

bitflags! {
    /// Permissions of the 0.11 table. Nothing is held by default.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Perms: u16 {
        /// Names and descriptions in reads.
        const READ_NAMES = 1 << 0;
        /// Own text, `text`, text requests.
        const READ_TEXT = 1 << 1;
        /// `attr`.
        const READ_ATTRIBUTES = 1 << 2;
        /// `facts.*`.
        const CONTRIBUTE_FACTS = 1 << 3;
        /// `output.*`.
        const SPEAK = 1 << 4;
        /// `move-cursor`, `request-mode`.
        const NAVIGATE = 1 << 5;
        /// `activate`, `focus`.
        const ACT = 1 << 6;
        /// `pointer-click`.
        const POINTER = 1 << 7;
        /// State directory quota.
        const STORAGE = 1 << 8;
        /// `[[input]]` and `[[pass-keys]]` rows: item focus and pass-through keys (ADR-0032).
        /// Releasing a key is not input power (ADR-0031 I-L7), so every tier may hold it.
        const INPUT_POLICY = 1 << 9;
        /// `structure.*`: list extent (`set-extent`, ADR-0030); containers (ADR-0029) later.
        /// Never system-scope access and never a value: every tier may hold it (ADR-0029).
        const STRUCTURE = 1 << 10;
        /// `vactions.offer` / `withdraw`: declare virtual actions (ADR-0028 §2.4).
        const OFFER_ACTIONS = 1 << 11;
        /// `keys` steps: inject declared chords (ADR-0032 KS-1; third parties with consent).
        const KEYS = 1 << 12;
        /// `hover` steps: pointer motion without a button (ADR-0032 §4.2; third parties with consent).
        const HOVER = 1 << 13;
        /// `activate` steps and the `activate` effect: fixed in-page Web Bridge dispatch
        /// (ADR-0040 §2.1/§2.5; T2 first-party only in 0.12).
        const WEB_EVENTS = 1 << 14;
    }
}

/// A permission name that does not exist in 0.11.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PermError {
    /// `net:*`, `clipboard-*`, `observe-typing`, `observe-all-apps` are not in 0.11.
    #[error("permission `{0}` is not available in 0.11")]
    NotInThisVersion(String),
    /// Not a permission name.
    #[error("unknown permission `{0}`")]
    Unknown(String),
    /// The tier may never hold it.
    #[error("permission `{0}` is never granted to this tier")]
    ForbiddenForTier(&'static str),
}

/// Parse a manifest permission name.
pub fn parse_perm(name: &str) -> Result<Perms, PermError> {
    match name {
        "read-names" => Ok(Perms::READ_NAMES),
        "read-text" => Ok(Perms::READ_TEXT),
        "read-attributes" => Ok(Perms::READ_ATTRIBUTES),
        "contribute-facts" => Ok(Perms::CONTRIBUTE_FACTS),
        "speak" => Ok(Perms::SPEAK),
        "navigate" => Ok(Perms::NAVIGATE),
        "act" => Ok(Perms::ACT),
        "pointer" => Ok(Perms::POINTER),
        "storage" => Ok(Perms::STORAGE),
        "input-policy" => Ok(Perms::INPUT_POLICY),
        "structure" => Ok(Perms::STRUCTURE),
        "offer-actions" => Ok(Perms::OFFER_ACTIONS),
        "keys" => Ok(Perms::KEYS),
        "hover" => Ok(Perms::HOVER),
        "web-events" => Ok(Perms::WEB_EVENTS),
        n if n.starts_with("net:")
            || n.starts_with("clipboard-")
            || n == "observe-typing"
            || n == "observe-all-apps" =>
        {
            Err(PermError::NotInThisVersion(n.to_string()))
        }
        n => Err(PermError::Unknown(n.to_string())),
    }
}

/// Permissions a tier may ever hold, before consent. `pointer` is T2 only (QP-5).
#[must_use]
pub fn tier_ceiling(tier: TrustTier) -> Perms {
    match tier {
        TrustTier::FirstParty => Perms::all(),
        TrustTier::TrustedThirdParty | TrustTier::Untrusted | TrustTier::Dev => {
            Perms::all().difference(Perms::POINTER | Perms::WEB_EVENTS)
        }
    }
}

/// Permissions that need per-plugin user consent for third parties (AC-3 `act`; ADR-0032
/// §4.5: `keys` and `hover` too; `web-events` is T2-first-party only, never consented for T3).
const CONSENT_FOR_THIRD_PARTY: Perms = Perms::ACT.union(Perms::KEYS).union(Perms::HOVER);

/// The effective grant: `declared ∩ ceiling(tier)`, minus consent-gated bits the user has not
/// confirmed. `declared` empty means nothing is granted.
#[must_use]
pub fn effective_grants(declared: Perms, tier: TrustTier, consented: Perms) -> Perms {
    let mut g = declared & tier_ceiling(tier);
    if tier.is_third_party() {
        g.remove(CONSENT_FOR_THIRD_PARTY.difference(consented));
    }
    g
}

/// The system scopes SS-1..SS-4 (ADR-0026 §2.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemScope {
    /// SS-1 authentication prompts, unlock and login screens.
    Authentication,
    /// SS-2 Shell modal system dialogs.
    ShellDialog,
    /// SS-3 secret nodes and their subtrees.
    SecretNode,
    /// SS-4 gorca's own UI.
    GorcaUi,
}

impl SystemScope {
    /// Every system scope.
    pub const ALL: [Self; 4] = [
        Self::Authentication,
        Self::ShellDialog,
        Self::SecretNode,
        Self::GorcaUi,
    ];
}

/// May a plugin of `tier` match, read, target, bind keys in or speak over `scope`?
/// Third parties (every non-first-party tier) never may.
#[must_use]
pub fn tier_may_enter(tier: TrustTier, scope: SystemScope) -> bool {
    match (tier, scope) {
        (
            TrustTier::FirstParty,
            SystemScope::Authentication
            | SystemScope::ShellDialog
            | SystemScope::SecretNode
            | SystemScope::GorcaUi,
        ) => true,
        (
            TrustTier::TrustedThirdParty | TrustTier::Untrusted | TrustTier::Dev,
            SystemScope::Authentication
            | SystemScope::ShellDialog
            | SystemScope::SecretNode
            | SystemScope::GorcaUi,
        ) => false,
    }
}

/// The match-path gate: may a selector of `tier` match a node whose system scope is `scope`?
/// `None` (an ordinary node) always may.
#[must_use]
pub fn selector_may_match(tier: TrustTier, scope: Option<SystemScope>) -> bool {
    scope.is_none_or(|s| tier_may_enter(tier, s))
}

#[cfg(test)]
mod tests {
    use super::*;

    const THIRD: [TrustTier; 3] = [
        TrustTier::TrustedThirdParty,
        TrustTier::Untrusted,
        TrustTier::Dev,
    ];

    #[test]
    fn nothing_declared_nothing_granted() {
        for t in [TrustTier::FirstParty].into_iter().chain(THIRD) {
            assert_eq!(
                effective_grants(Perms::empty(), t, Perms::all()),
                Perms::empty()
            );
        }
    }

    #[test]
    fn third_party_never_holds_pointer_and_needs_consent_for_act() {
        for t in THIRD {
            let g = effective_grants(
                Perms::POINTER | Perms::ACT | Perms::SPEAK,
                t,
                Perms::empty(),
            );
            assert_eq!(g, Perms::SPEAK);
            let g = effective_grants(Perms::POINTER | Perms::ACT, t, Perms::ACT | Perms::POINTER);
            assert_eq!(g, Perms::ACT);
        }
        let g = effective_grants(
            Perms::POINTER | Perms::ACT,
            TrustTier::FirstParty,
            Perms::empty(),
        );
        assert_eq!(g, Perms::POINTER | Perms::ACT);
        // `web-events` is T2 first-party only: T3 can never hold it, even with full consent.
        for t in THIRD {
            let g = effective_grants(Perms::WEB_EVENTS | Perms::ACT, t, Perms::all());
            assert_eq!(g, Perms::ACT, "{t:?}");
            assert!(!tier_ceiling(t).contains(Perms::WEB_EVENTS), "{t:?}");
        }
        assert!(
            effective_grants(Perms::WEB_EVENTS, TrustTier::FirstParty, Perms::empty())
                .contains(Perms::WEB_EVENTS)
        );
    }

    #[test]
    fn third_parties_never_enter_a_system_scope() {
        for t in THIRD {
            for s in SystemScope::ALL {
                assert!(!tier_may_enter(t, s), "{t:?} {s:?}");
            }
        }
        for s in SystemScope::ALL {
            assert!(tier_may_enter(TrustTier::FirstParty, s));
        }
    }

    #[test]
    fn permission_names() {
        assert_eq!(parse_perm("speak"), Ok(Perms::SPEAK));
        assert_eq!(parse_perm("web-events"), Ok(Perms::WEB_EVENTS));
        assert!(matches!(
            parse_perm("net:any"),
            Err(PermError::NotInThisVersion(_))
        ));
        assert!(matches!(
            parse_perm("clipboard-read"),
            Err(PermError::NotInThisVersion(_))
        ));
        assert!(matches!(parse_perm("root"), Err(PermError::Unknown(_))));
    }

    #[test]
    fn a_third_party_selector_never_matches_a_system_scope() {
        for t in THIRD {
            assert!(selector_may_match(t, None));
            for s in SystemScope::ALL {
                assert!(!selector_may_match(t, Some(s)), "{t:?} {s:?}");
            }
        }
        assert!(selector_may_match(
            TrustTier::FirstParty,
            Some(SystemScope::SecretNode)
        ));
    }
}
