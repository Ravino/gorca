// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared test support for the M23-0 fact-runtime tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gorca_fact_api::{
    AnchorKinds, BindInfo, PeerProof, PrivacyClass, Scope, ScopeLookup, SourceDescriptor,
    SourceGrant, StableIdentity, TokenBucket,
};
use gorca_model::fact::{
    Basis, BindGen, Confidence, Fact, FactValue, PropValue, SourceId, SrcSeq, Subject,
};
use gorca_model::ids::{AppId, ConnectorId, NodeKey};
use gorca_model::sem::{BindQuality, Group, GroupCode, SourceClass, TrustTier};

/// A writer-side lookup over plain test tables. `has_register` is deliberately empty: the
/// runtime overrides it from its own register book (the contract's `ScopeLookup` has no source
/// argument, so the runtime wraps the writer's lookup per source).
#[derive(Default)]
pub struct TestWriter {
    pub nodes: HashMap<NodeKey, Scope>,
    pub binds: HashMap<Subject, BindInfo>,
    pub privacy: HashMap<Subject, PrivacyClass>,
    pub recent_docs: Vec<Option<u64>>,
    pub registers: HashSet<(Subject, GroupCode)>,
}

impl TestWriter {
    pub fn bind_node(
        &mut self,
        node: NodeKey,
        scope: Scope,
        quality: BindQuality,
        generation: u32,
    ) {
        self.nodes.insert(node, scope);
        self.binds.insert(
            Subject::Node(node),
            BindInfo {
                quality,
                generation: BindGen(generation),
            },
        );
    }

    pub fn bind(&mut self, subject: Subject, quality: BindQuality, generation: BindGen) {
        self.binds.insert(
            subject,
            BindInfo {
                quality,
                generation,
            },
        );
    }

    pub fn secret(&mut self, subject: Subject) {
        self.privacy.insert(subject, PrivacyClass::Secret);
    }

    pub fn restricted(&mut self, subject: Subject) {
        self.privacy.insert(subject, PrivacyClass::Restricted);
    }
}

impl ScopeLookup for TestWriter {
    fn node_scope(&self, node: NodeKey) -> Option<Scope> {
        self.nodes.get(&node).copied()
    }

    fn was_recent_doc(&self, doc: Option<u64>, _pinned: Scope) -> bool {
        self.recent_docs.contains(&doc)
    }

    fn bind(&self, subject: &Subject, _pinned: Scope) -> BindInfo {
        self.binds
            .get(subject)
            .copied()
            .unwrap_or(BindInfo::UNBOUND)
    }

    fn privacy(&self, subject: &Subject) -> PrivacyClass {
        self.privacy
            .get(subject)
            .copied()
            .unwrap_or(PrivacyClass::Normal)
    }

    fn has_register(&self, subject: &Subject, group: GroupCode) -> bool {
        self.registers.contains(&(subject.clone(), group))
    }
}

pub fn app(serial: u32) -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial,
    }
}

pub fn node(app_id: AppId, local: u64) -> NodeKey {
    NodeKey {
        app: app_id,
        local: gorca_model::ids::LocalId(local),
    }
}

pub fn scope_app(serial: u32) -> Scope {
    Scope {
        app: app(serial),
        doc: None,
        site: None,
        tab: None,
    }
}

pub fn scope_doc(app_serial: u32, doc: u64, site: Option<u64>, tab: Option<u64>) -> Scope {
    Scope {
        app: app(app_serial),
        doc: Some(doc),
        site,
        tab,
    }
}

pub fn descriptor(name: &str, class: SourceClass) -> SourceDescriptor {
    SourceDescriptor {
        name: Arc::from(name),
        class,
        version: (1, 0),
        anchors: AnchorKinds::ALL,
        wants: gorca_fact_api::InputNeeds::NONE,
    }
}

pub fn identity(name: &str, peer: &str) -> StableIdentity {
    StableIdentity {
        name: Arc::from(name),
        peer: PeerProof::Extension(Arc::from(peer)),
        tier: TrustTier::T2FirstParty,
    }
}

/// A permissive but bounded grant for tests, within the tier's policy ceilings: all non-primary
/// semantic groups + all evidence, minimum binding/floor.
pub fn grant(class: SourceClass, tier: TrustTier) -> SourceGrant {
    let mut g = SourceGrant::new(class, tier);
    g.anchors = AnchorKinds::ALL;
    g.semantic_groups = gorca_fact_api::all_semantic_groups();
    g.evidence_groups = gorca_fact_api::EvidenceMask::ALL;
    let (rate, max_registers, max_parked) = match tier {
        TrustTier::T3Untrusted => (TokenBucket::new(1000, 4000), 1024, 128),
        TrustTier::T0Core | TrustTier::T1Platform | TrustTier::T2FirstParty => {
            (TokenBucket::new(100_000, 100_000), 4096, 256)
        }
    };
    g.rate = rate;
    g.max_registers = max_registers;
    g.max_port_entries = gorca_fact_api::derive_port_cap(max_registers);
    g.max_parked = max_parked;
    g.conf_floor = [gorca_fact_api::MIN_CONF_FLOOR; 3];
    g
}

pub fn name_fact(
    subject: Subject,
    seq: u64,
    name: &str,
    p_milli: u16,
    ttl_ms: Option<u32>,
) -> Fact {
    Fact {
        subject,
        group: Group::Name.group_code(),
        value: FactValue::Value(PropValue::Name(Arc::from(name))),
        seq: SrcSeq(seq),
        conf: Confidence::from_p_milli(p_milli),
        basis: Basis::None,
        ttl_ms,
    }
}

/// Name group with a Description payload: a shape mismatch, rejected as `Malformed`.
pub fn malformed_fact(subject: Subject, seq: u64) -> Fact {
    let mut f = name_fact(subject, seq, "x", 990, None);
    f.value = FactValue::Value(PropValue::Description(Arc::from("wrong shape")));
    f
}

pub fn unregistered_fact(subject: Subject, seq: u64) -> Fact {
    let mut f = name_fact(subject, seq, "x", 990, None);
    f.group = GroupCode(0x1234);
    f
}

pub fn description_fact(subject: Subject, seq: u64, text: &str) -> Fact {
    Fact {
        subject,
        group: Group::Description.group_code(),
        value: FactValue::Value(PropValue::Description(Arc::from(text))),
        seq: SrcSeq(seq),
        conf: Confidence::from_p_milli(990),
        basis: Basis::None,
        ttl_ms: None,
    }
}

pub fn retract_fact(subject: Subject, group: Group, seq: u64) -> Fact {
    Fact {
        subject,
        group: group.group_code(),
        value: FactValue::Retract,
        seq: SrcSeq(seq),
        conf: Confidence::from_p_milli(990),
        basis: Basis::None,
        ttl_ms: None,
    }
}

pub fn id(slot: u32, generation: u32) -> SourceId {
    SourceId { slot, generation }
}
