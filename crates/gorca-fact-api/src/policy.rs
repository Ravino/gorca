// SPDX-License-Identifier: GPL-3.0-or-later
//! Grant policy for non-primary sources (ADR-0024 sections 2.1, 2.6, 2.7 and 2.10).
//!
//! The runtime never trusts a source's own class, tier or limits: the core computes a
//! [`SourceGrant`] from the descriptor, the manifest permission, the user's opt-in and safe
//! mode. Every non-primary source is off by default (TP-2) and safe mode disables all of them.

use crate::descriptor::SourceDescriptor;
use crate::grant::{EvidenceMask, GROUP_CLASSES, PrivacyGrant, SourceGrant, TokenBucket};
use gorca_model::sem::{BindQuality, EvidenceKind, Group, GroupMask, SourceClass, TrustTier};

/// Maximum parked anchors per (source, scope) (ADR-0024 section 2.3.2).
pub const MAX_PARKED: u16 = 256;

/// Lowest confidence floor any non-primary grant may take (ADR-0024 section 2.5: below 0.80
/// is stored for `explain` but never wins).
pub const MIN_CONF_FLOOR: u16 = 800;

/// Binding minimums a grant may never weaken (ADR-0024 section 2.3.2).
pub(crate) const MIN_BIND: [BindQuality; GROUP_CLASSES] = [
    BindQuality::Unique,
    BindQuality::Heuristic,
    BindQuality::Geometric,
];

/// Policy ceiling of one trust tier (TP-5 boundedness). The grant policy clamps every
/// caller-supplied field to these ceilings, and `attach` rejects a grant above them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct TierCeilings {
    max_registers: u32,
    rate_capacity: u32,
    rate_per_sec: u32,
    max_parked: u16,
    synthetic: u32,
    allow_restricted: bool,
}

const fn tier_ceilings(tier: TrustTier) -> TierCeilings {
    match tier {
        TrustTier::T0Core | TrustTier::T1Platform => TierCeilings {
            max_registers: 65_536,
            rate_capacity: 100_000,
            rate_per_sec: 400_000,
            max_parked: MAX_PARKED,
            synthetic: 4096,
            allow_restricted: true,
        },
        TrustTier::T2FirstParty => TierCeilings {
            max_registers: 16_384,
            rate_capacity: 1_000_000,
            rate_per_sec: 4_000_000,
            max_parked: MAX_PARKED,
            synthetic: 1024,
            allow_restricted: true,
        },
        TrustTier::T3Untrusted => TierCeilings {
            max_registers: 1024,
            rate_capacity: 1000,
            rate_per_sec: 4000,
            max_parked: 128,
            synthetic: 128,
            allow_restricted: false,
        },
    }
}

const fn required_min_bind(i: usize) -> BindQuality {
    match i {
        0 => MIN_BIND[0],
        1 => MIN_BIND[1],
        _ => MIN_BIND[2],
    }
}

fn clamp_min_bind(requested: BindQuality, required: BindQuality) -> BindQuality {
    if requested.at_least(required) {
        requested
    } else {
        required
    }
}

/// True when `grant` satisfies every class and tier ceiling of the policy. `attach` uses this
/// so a caller-built `SourceGrant` cannot bypass the grant policy.
#[must_use]
pub fn grant_is_within_policy(grant: &SourceGrant) -> bool {
    match grant.class {
        SourceClass::Secondary if grant.tier != TrustTier::T2FirstParty => return false,
        SourceClass::Secondary | SourceClass::Inferred => {}
        SourceClass::Primary | SourceClass::Annotation => return false,
    }
    let ceilings = tier_ceilings(grant.tier);
    let allowed_semantic = all_semantic_groups();
    if grant.semantic_groups.0 & !allowed_semantic.0 != 0 {
        return false;
    }
    if grant.evidence_groups.0 & !EvidenceMask::ALL.0 != 0 {
        return false;
    }
    if (0..GROUP_CLASSES).any(|i| !grant.min_bind[i].at_least(required_min_bind(i))) {
        return false;
    }
    if (0..GROUP_CLASSES)
        .any(|i| grant.conf_floor[i] < MIN_CONF_FLOOR || grant.conf_floor[i] > 1000)
    {
        return false;
    }
    if grant.rate.capacity > ceilings.rate_capacity || grant.rate.per_sec > ceilings.rate_per_sec {
        return false;
    }
    if grant.max_registers == 0 || grant.max_registers > ceilings.max_registers {
        return false;
    }
    if grant.max_port_entries != derive_port_cap(grant.max_registers) {
        return false;
    }
    if grant.max_parked > ceilings.max_parked {
        return false;
    }
    if grant.privacy.allow_restricted && !ceilings.allow_restricted {
        return false;
    }
    match grant.synthetic {
        None => true,
        Some(n) => grant.class == SourceClass::Inferred && n <= ceilings.synthetic,
    }
}

/// The port cap derived from the register cap (ADR-0024 section 2.6: one port entry per pending
/// register; a quarter of the registers with a floor of one).
#[must_use]
pub const fn derive_port_cap(max_registers: u32) -> u32 {
    let cap = max_registers / 4;
    if cap == 0 && max_registers > 0 {
        1
    } else {
        cap
    }
}

/// Every semantic group a non-primary source may write (the primary-only rare text excluded).
#[must_use]
pub fn all_semantic_groups() -> GroupMask {
    Group::ALL
        .iter()
        .filter(|g| !g.is_primary_only())
        .fold(GroupMask::EMPTY, |m, g| m.with(*g))
}

/// What a manifest or the core asks for. The core validates it against the class rules.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrantRequest {
    pub class: SourceClass,
    pub tier: TrustTier,
    pub semantic_groups: GroupMask,
    pub evidence_groups: EvidenceMask,
    pub min_bind: [BindQuality; GROUP_CLASSES],
    pub conf_floor: [u16; GROUP_CLASSES],
    pub rate: Option<TokenBucket>,
    pub max_registers: u32,
    pub privacy: PrivacyGrant,
    pub synthetic: Option<u32>,
}

impl Default for GrantRequest {
    fn default() -> GrantRequest {
        GrantRequest {
            class: SourceClass::Inferred,
            tier: TrustTier::T3Untrusted,
            semantic_groups: all_semantic_groups(),
            evidence_groups: EvidenceMask::ALL,
            min_bind: [
                BindQuality::Unique,
                BindQuality::Heuristic,
                BindQuality::Geometric,
            ],
            // Matches the fused side table's standard grant: below 0.80 is stored for explain
            // but never wins.
            conf_floor: [800; GROUP_CLASSES],
            rate: None,
            max_registers: 4096,
            privacy: PrivacyGrant::default(),
            synthetic: None,
        }
    }
}

/// The core's grant policy (settings + manifest + trust tier).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GrantPolicy {
    /// Safe mode disables every non-primary source (extensions, browser bus, inference).
    pub safe_mode: bool,
}

impl GrantPolicy {
    #[must_use]
    pub const fn new(safe_mode: bool) -> GrantPolicy {
        GrantPolicy { safe_mode }
    }

    /// Compute a grant. `permitted` is the manifest permission (`contribute-facts`) plus the
    /// user's opt-in (TP-2); `None` means the source stays off.
    #[must_use]
    pub fn grant(
        &self,
        descriptor: &SourceDescriptor,
        request: &GrantRequest,
        permitted: bool,
    ) -> Option<SourceGrant> {
        if self.safe_mode || !permitted {
            return None;
        }
        if descriptor.class != request.class {
            return None;
        }
        match descriptor.class {
            // Primary sources keep their transports and do not use the runtime contract;
            // annotation content is spoken only by explicit commands (M25) and is never fused
            // through `admit`, so no fused grant is issued here either.
            SourceClass::Primary | SourceClass::Annotation => return None,
            SourceClass::Secondary => {
                // Secondary is reserved to first-party/reviewed add-ons (ADR-0024 section 2.10).
                if request.tier != TrustTier::T2FirstParty {
                    return None;
                }
            }
            SourceClass::Inferred => {}
        }
        let ceilings = tier_ceilings(request.tier);
        let rate = request.rate.unwrap_or(match request.tier {
            TrustTier::T0Core | TrustTier::T1Platform => TokenBucket::new(1000, 4000),
            TrustTier::T2FirstParty => TokenBucket::new(500, 2500),
            TrustTier::T3Untrusted => TokenBucket::new(200, 1000),
        });
        let rate = TokenBucket::new(
            rate.capacity.min(ceilings.rate_capacity),
            rate.per_sec.min(ceilings.rate_per_sec),
        );
        let max_registers = request.max_registers.clamp(1, ceilings.max_registers);
        let semantic_groups = GroupMask(request.semantic_groups.0 & all_semantic_groups().0);
        let evidence_groups = EvidenceMask(request.evidence_groups.0 & EvidenceMask::ALL.0);
        let mut min_bind = request.min_bind;
        let mut conf_floor = request.conf_floor;
        for i in 0..GROUP_CLASSES {
            min_bind[i] = clamp_min_bind(min_bind[i], required_min_bind(i));
            conf_floor[i] = conf_floor[i].clamp(MIN_CONF_FLOOR, 1000);
        }
        let synthetic = match descriptor.class {
            SourceClass::Inferred => request.synthetic.map(|n| n.min(ceilings.synthetic)),
            SourceClass::Primary | SourceClass::Secondary | SourceClass::Annotation => None,
        };
        Some(SourceGrant {
            class: descriptor.class,
            anchors: descriptor.anchors,
            tier: request.tier,
            semantic_groups,
            evidence_groups,
            min_bind,
            conf_floor,
            rate,
            max_registers,
            max_port_entries: derive_port_cap(max_registers),
            max_parked: ceilings.max_parked,
            synthetic,
            privacy: PrivacyGrant {
                allow_restricted: request.privacy.allow_restricted && ceilings.allow_restricted,
            },
        })
    }

    /// The default extension grant: Inferred facts, all non-primary-only semantic groups and all
    /// evidence; first-party extensions are T2, every other tier is T3.
    #[must_use]
    pub fn extension_grant(
        &self,
        descriptor: &SourceDescriptor,
        request: &GrantRequest,
        permitted: bool,
    ) -> Option<SourceGrant> {
        self.grant(descriptor, request, permitted)
    }
}

/// The trust tier of an extension package: first-party packages are T2, everything else T3.
#[must_use]
pub const fn extension_tier(first_party: bool) -> TrustTier {
    if first_party {
        TrustTier::T2FirstParty
    } else {
        TrustTier::T3Untrusted
    }
}

/// Every evidence kind fits the default request; keeps the mask complete if a kind is appended.
const _: () = assert!(EvidenceMask::ALL.0 == 0x1ff);
const _: () = assert!(EvidenceKind::ALL.len() == 9);

/// A grant for a first-party test source (used by fixtures and M23-0 tests).
#[must_use]
pub fn test_source_grant(
    descriptor: &SourceDescriptor,
    request: &GrantRequest,
) -> Option<SourceGrant> {
    GrantPolicy::default().grant(descriptor, request, true)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::descriptor::{AnchorKinds, InputNeeds};
    use crate::grant::GROUP_CLASSES;

    fn descriptor(class: SourceClass, anchors: AnchorKinds) -> SourceDescriptor {
        SourceDescriptor {
            name: Arc::from("fixture"),
            class,
            version: (1, 0),
            anchors,
            wants: InputNeeds::NONE,
        }
    }

    #[test]
    fn safe_mode_and_opt_in_disable_every_grant() {
        let d = descriptor(SourceClass::Inferred, AnchorKinds::DOM_ID);
        let req = GrantRequest::default();
        assert!(GrantPolicy::new(false).grant(&d, &req, true).is_some());
        assert!(GrantPolicy::new(true).grant(&d, &req, true).is_none());
        assert!(GrantPolicy::new(false).grant(&d, &req, false).is_none());
    }

    #[test]
    fn primary_and_annotation_have_no_fused_grant_and_secondary_is_t2_only() {
        let req = GrantRequest::default();
        let p = descriptor(SourceClass::Primary, AnchorKinds::ALL);
        assert!(GrantPolicy::default().grant(&p, &req, true).is_none());
        let a = descriptor(SourceClass::Annotation, AnchorKinds::ALL);
        assert!(GrantPolicy::default().grant(&a, &req, true).is_none());
        let s = descriptor(SourceClass::Secondary, AnchorKinds::DOM_ID);
        let mut sreq = GrantRequest {
            class: SourceClass::Secondary,
            ..GrantRequest::default()
        };
        assert!(GrantPolicy::default().grant(&s, &sreq, true).is_none());
        sreq.tier = TrustTier::T2FirstParty;
        let g = GrantPolicy::default().grant(&s, &sreq, true);
        assert!(g.is_some());
        let g =
            g.unwrap_or_else(|| SourceGrant::new(SourceClass::Secondary, TrustTier::T2FirstParty));
        assert_eq!(g.anchors, AnchorKinds::DOM_ID);
        assert_eq!(g.max_port_entries, derive_port_cap(g.max_registers));
        assert_eq!(g.max_parked, MAX_PARKED);
    }

    #[test]
    fn port_cap_is_derived_from_registers() {
        assert_eq!(derive_port_cap(4096), 1024);
        assert_eq!(derive_port_cap(1), 1);
        assert_eq!(derive_port_cap(0), 0);
        assert_eq!(derive_port_cap(3), 1);
    }

    #[test]
    fn extension_tier_and_default_request() {
        assert_eq!(extension_tier(true), TrustTier::T2FirstParty);
        assert_eq!(extension_tier(false), TrustTier::T3Untrusted);
        let req = GrantRequest::default();
        assert_eq!(req.class, SourceClass::Inferred);
        assert_eq!(req.tier, TrustTier::T3Untrusted);
        assert_eq!(req.min_bind.len(), GROUP_CLASSES);
        assert!(req.semantic_groups.has(Group::Name));
        assert!(!req.semantic_groups.has(Group::RoleDescription));
        assert!(req.evidence_groups.has(EvidenceKind::HintTitleAttr));
    }

    #[test]
    fn tier_ceilings_clamp_oversized_and_primary_only_requests() {
        let d = descriptor(SourceClass::Inferred, AnchorKinds::ALL);
        let primary_only = Group::ALL
            .iter()
            .filter(|g| g.is_primary_only())
            .fold(GroupMask::EMPTY, |m, g| m.with(*g));
        assert!(primary_only.0 != 0);
        let all_groups = Group::ALL.iter().fold(GroupMask::EMPTY, |m, g| m.with(*g));
        let req = GrantRequest {
            class: SourceClass::Inferred,
            tier: TrustTier::T3Untrusted,
            semantic_groups: all_groups,
            evidence_groups: EvidenceMask(0xffff),
            min_bind: [BindQuality::Unbound; GROUP_CLASSES],
            conf_floor: [0; GROUP_CLASSES],
            rate: Some(TokenBucket::new(u32::MAX, u32::MAX)),
            max_registers: u32::MAX,
            privacy: PrivacyGrant {
                allow_restricted: true,
            },
            synthetic: Some(u32::MAX),
        };
        let g = GrantPolicy::default()
            .grant(&d, &req, true)
            .expect("T3 grant");
        assert_eq!(g.max_registers, 1024);
        assert_eq!(g.max_port_entries, derive_port_cap(1024));
        assert_eq!(g.rate.capacity, 1000);
        assert_eq!(g.rate.per_sec, 4000);
        assert_eq!(g.max_parked, 128);
        assert!(!g.privacy.allow_restricted);
        assert_eq!(g.synthetic, Some(128));
        assert_eq!(g.semantic_groups.0 & primary_only.0, 0);
        assert!(g.semantic_groups.has(Group::Name));
        assert_eq!(g.evidence_groups, EvidenceMask::ALL);
        assert_eq!(
            g.min_bind,
            [
                BindQuality::Unique,
                BindQuality::Heuristic,
                BindQuality::Geometric
            ]
        );
        assert!(
            g.conf_floor
                .iter()
                .all(|f| *f >= MIN_CONF_FLOOR && *f <= 1000)
        );
        assert!(grant_is_within_policy(&g));

        // A caller-built grant outside the tier ceilings is rejected by validation.
        let mut bad = g.clone();
        bad.max_registers = u32::MAX;
        bad.max_port_entries = u32::MAX / 4;
        assert!(!grant_is_within_policy(&bad));
        let mut bad = g.clone();
        bad.rate = TokenBucket::new(u32::MAX, u32::MAX);
        assert!(!grant_is_within_policy(&bad));
        let mut bad = g.clone();
        bad.semantic_groups = all_groups;
        assert!(!grant_is_within_policy(&bad));
        let mut bad = g;
        bad.privacy.allow_restricted = true;
        assert!(!grant_is_within_policy(&bad));
    }

    #[test]
    fn secondary_t3_and_annotation_grants_are_rejected() {
        let s = descriptor(SourceClass::Secondary, AnchorKinds::ALL);
        let req = GrantRequest {
            class: SourceClass::Secondary,
            tier: TrustTier::T3Untrusted,
            ..GrantRequest::default()
        };
        assert!(GrantPolicy::default().grant(&s, &req, true).is_none());
        let a = descriptor(SourceClass::Annotation, AnchorKinds::ALL);
        let areq = GrantRequest {
            class: SourceClass::Annotation,
            ..GrantRequest::default()
        };
        assert!(GrantPolicy::default().grant(&a, &areq, true).is_none());
    }
}
