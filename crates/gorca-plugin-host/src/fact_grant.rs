// SPDX-License-Identifier: GPL-3.0-or-later
//! Bridge from plugin packages to ADR-0024 fact-source grants.
//!
//! A plugin never chooses its own trust tier or class: the package loader and the core supply
//! them. This module only reduces the package's tier and effective permissions to the grant
//! request the fact runtime validates (`GrantPolicy`), keeping safe mode and the missing
//! `contribute-facts` permission fail-closed.

use gorca_fact_api::{
    EvidenceMask, GrantPolicy, GrantRequest, SourceDescriptor, SourceGrant, all_semantic_groups,
    extension_tier,
};
use gorca_model::sem::{EvidenceKind, Group, GroupMask, SourceClass, TrustTier as FactTier};

use crate::package::ContributeFacts;
use crate::trust::{Perms, TrustTier, effective_grants};

/// Plugin trust tier to the ADR-0024 tier: first-party is T2, every third-party tier is T3.
#[must_use]
pub fn fact_tier(tier: TrustTier) -> FactTier {
    extension_tier(!tier.is_third_party())
}

fn requested_groups(contribution: &ContributeFacts) -> Option<(GroupMask, EvidenceMask)> {
    let Some(groups) = &contribution.groups else {
        return Some((all_semantic_groups(), EvidenceMask::ALL));
    };
    let mut semantic = GroupMask::EMPTY;
    let mut evidence = EvidenceMask::EMPTY;
    for name in groups {
        if let Some(group) = Group::from_name(name) {
            if group.is_primary_only() {
                return None;
            }
            semantic = semantic.with(group);
        } else {
            let kind = EvidenceKind::from_name(name)?;
            evidence = evidence.with(kind);
        }
    }
    Some((semantic, evidence))
}

/// Compute a fact-source grant for a plugin contribution.
///
/// `declared` is the manifest's permission set, `consented` the user's per-plugin consent;
/// `contribution` is the manifest's `[permissions.contribute-facts]` table (`None` keeps the
/// permission default: inferred class with all non-primary semantic and evidence groups);
/// `safe_mode` disables every non-primary source even when the permission is present.
#[must_use]
pub fn extension_fact_grant(
    descriptor: &SourceDescriptor,
    declared: Perms,
    consented: Perms,
    tier: TrustTier,
    safe_mode: bool,
    contribution: Option<&ContributeFacts>,
) -> Option<SourceGrant> {
    let effective = effective_grants(declared, tier, consented);
    effective_fact_grant(descriptor, effective, tier, safe_mode, contribution)
}

/// Compute a fact-source grant from the **effective** permissions already reduced by the package
/// loader (`declared ∩ ceiling(tier)` minus unconsented third-party bits). The daemon holds the
/// effective grants of a loaded package, not the raw consent set, so the plugin fact-source path
/// uses this form; the result is identical to [`extension_fact_grant`].
#[must_use]
pub fn effective_fact_grant(
    descriptor: &SourceDescriptor,
    effective: Perms,
    tier: TrustTier,
    safe_mode: bool,
    contribution: Option<&ContributeFacts>,
) -> Option<SourceGrant> {
    let permitted = effective.contains(Perms::CONTRIBUTE_FACTS);
    let (class, semantic_groups, evidence_groups) = match contribution {
        None => (descriptor.class, all_semantic_groups(), EvidenceMask::ALL),
        Some(contribution) => {
            let class = match contribution.class.as_deref() {
                None => descriptor.class,
                Some("inferred") => SourceClass::Inferred,
                Some("secondary") => SourceClass::Secondary,
                Some(_) => return None,
            };
            if class != descriptor.class {
                return None;
            }
            let (semantic, evidence) = requested_groups(contribution)?;
            (class, semantic, evidence)
        }
    };
    let request = GrantRequest {
        class,
        tier: fact_tier(tier),
        semantic_groups,
        evidence_groups,
        ..GrantRequest::default()
    };
    GrantPolicy::new(safe_mode).extension_grant(descriptor, &request, permitted)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gorca_fact_api::{AnchorKinds, first_party_descriptor};
    use gorca_model::sem::{SourceClass, TrustTier as FactTierForTest};

    use super::*;

    fn grant_of(
        descriptor: &SourceDescriptor,
        tier: TrustTier,
        contribution: Option<&ContributeFacts>,
    ) -> Option<SourceGrant> {
        extension_fact_grant(
            descriptor,
            Perms::CONTRIBUTE_FACTS,
            Perms::empty(),
            tier,
            false,
            contribution,
        )
    }

    #[test]
    fn tiers_map_first_party_to_t2_and_others_to_t3() {
        assert_eq!(
            fact_tier(TrustTier::FirstParty),
            FactTierForTest::T2FirstParty
        );
        for tier in [
            TrustTier::TrustedThirdParty,
            TrustTier::Untrusted,
            TrustTier::Dev,
        ] {
            assert_eq!(fact_tier(tier), FactTierForTest::T3Untrusted);
        }
    }

    #[test]
    fn grant_requires_permission_and_respects_safe_mode() {
        let d = first_party_descriptor("ext", SourceClass::Inferred, AnchorKinds::DOM_ID);
        assert!(
            extension_fact_grant(
                &d,
                Perms::CONTRIBUTE_FACTS,
                Perms::empty(),
                TrustTier::FirstParty,
                false,
                None,
            )
            .is_some()
        );
        assert!(
            extension_fact_grant(
                &d,
                Perms::empty(),
                Perms::empty(),
                TrustTier::FirstParty,
                false,
                None,
            )
            .is_none()
        );
        assert!(
            extension_fact_grant(
                &d,
                Perms::CONTRIBUTE_FACTS,
                Perms::empty(),
                TrustTier::FirstParty,
                true,
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn third_party_gets_t3_limits_and_secondary_needs_first_party() {
        let inf = first_party_descriptor("ext", SourceClass::Inferred, AnchorKinds::DOM_ID);
        let g = grant_of(&inf, TrustTier::Untrusted, None).expect("third-party inferred grant");
        assert_eq!(g.tier, FactTierForTest::T3Untrusted);
        assert!(g.max_registers < 4096 && g.rate.capacity < 1000);
        assert!(!g.privacy.allow_restricted);

        let secondary = SourceDescriptor {
            name: Arc::from("ext"),
            class: SourceClass::Secondary,
            version: (1, 0),
            anchors: AnchorKinds::DOM_ID,
            wants: gorca_fact_api::InputNeeds::NONE,
        };
        assert!(grant_of(&secondary, TrustTier::FirstParty, None).is_some());
        assert!(grant_of(&secondary, TrustTier::Untrusted, None).is_none());
    }

    #[test]
    fn effective_form_matches_declared_and_consent_form() {
        let d = first_party_descriptor("ext", SourceClass::Inferred, AnchorKinds::DOM_ID);
        let direct = extension_fact_grant(
            &d,
            Perms::CONTRIBUTE_FACTS,
            Perms::CONTRIBUTE_FACTS,
            TrustTier::Untrusted,
            false,
            None,
        );
        let effective = effective_grants(
            Perms::CONTRIBUTE_FACTS,
            TrustTier::Untrusted,
            Perms::CONTRIBUTE_FACTS,
        );
        let reduced = effective_fact_grant(&d, effective, TrustTier::Untrusted, false, None);
        assert_eq!(direct, reduced);
    }

    #[test]
    fn manifest_subset_is_passed_to_the_grant() {
        let d = first_party_descriptor("ext", SourceClass::Inferred, AnchorKinds::DOM_ID);
        let subset = ContributeFacts {
            groups: Some(vec!["name".to_owned(), "hint.title_attr".to_owned()]),
            class: Some("inferred".to_owned()),
        };
        let g = grant_of(&d, TrustTier::FirstParty, Some(&subset)).expect("subset grant");
        assert!(g.semantic_groups.has(Group::Name));
        assert!(!g.semantic_groups.has(Group::Description));
        assert!(g.evidence_groups.has(EvidenceKind::HintTitleAttr));
        assert!(!g.evidence_groups.has(EvidenceKind::HintSrcName));
        // Primary-only groups and a class mismatch fail closed.
        let primary_only = ContributeFacts {
            groups: Some(vec!["roledescription".to_owned()]),
            class: None,
        };
        assert!(grant_of(&d, TrustTier::FirstParty, Some(&primary_only)).is_none());
        let wrong_class = ContributeFacts {
            groups: Some(vec!["name".to_owned()]),
            class: Some("secondary".to_owned()),
        };
        assert!(grant_of(&d, TrustTier::FirstParty, Some(&wrong_class)).is_none());
    }
}
