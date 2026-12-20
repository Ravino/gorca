// SPDX-License-Identifier: GPL-3.0-or-later
//! M23-0 integration with the fused model (`gorca-fuse`): facts admitted by the runtime go into
//! the real `SideTable` with its validity filter, epoch snapshot, TTL index and binding
//! generations. Verifies order independence, TTL/expiry, revocation equivalence and flood
//! isolation against the writer's own structures.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use gorca_fact_api::{
    Admitted, AnchorKinds, MaskKind, RuntimeConfig, RuntimeEvent, SliceBudget, SliceReport,
    SourceRuntime, SourceState, WriterKey, first_party_descriptor, first_party_identity,
};
use gorca_fuse::{
    AnchorId, EpochSnapshot, FactIn, FuseCtx, Grant, NodeIdx, Payload, Resolved, SideTable,
    SourceInfo, SourceState as FuseState, Status, Val, Write,
};
use gorca_model::fact::{BindGen, FactValue, PropValue, SourceId, Subject};
use gorca_model::sem::{BindQuality, GroupClass, GroupCode, SourceClass, TrustTier};
use support::*;

fn to_anchor(subject: &Subject) -> AnchorId {
    match subject {
        Subject::Node(n) => AnchorId::Node(NodeIdx(u32::try_from(n.local.0).unwrap_or(0))),
        Subject::Anchor(gorca_model::fact::AnchorKey::DomId {
            frame,
            shadow,
            id,
            dom_count,
        }) => AnchorId::Dom {
            id: Arc::clone(id),
            count: *dom_count,
            frame: frame.0,
            shadow: *shadow,
        },
        Subject::Anchor(gorca_model::fact::AnchorKey::Exact { space, id }) => AnchorId::Exact {
            space: space.0,
            id: *id,
        },
        Subject::Anchor(_) => AnchorId::Content(0),
    }
}

fn to_payload(group: GroupCode, value: &FactValue) -> Option<Payload> {
    match value {
        FactValue::Retract => Some(Payload::Retract),
        FactValue::Absent => match group.classify() {
            GroupClass::Semantic(g) => Some(Payload::Sem(Write::Absent(g))),
            GroupClass::Evidence(_) | GroupClass::Unregistered(_) => None,
        },
        FactValue::Value(PropValue::Name(s)) => {
            Some(Payload::Sem(Write::Val(Val::Name(Arc::clone(s)))))
        }
        FactValue::Value(PropValue::Description(s)) => {
            Some(Payload::Sem(Write::Val(Val::Description(Arc::clone(s)))))
        }
        FactValue::Value(PropValue::Level(l)) => Some(Payload::Sem(Write::Val(Val::Level(*l)))),
        FactValue::Value(PropValue::Role { role, .. }) => {
            Some(Payload::Sem(Write::Val(Val::Role(*role))))
        }
        FactValue::Value(PropValue::Evidence(ev)) => Some(Payload::Evidence(ev.clone())),
        FactValue::Value(_) => None,
    }
}

fn to_fact_in(source: SourceId, a: &Admitted, now_ms: u64) -> Option<FactIn> {
    let payload = to_payload(a.fact.group, &a.fact.value)?;
    Some(FactIn {
        source,
        anchor: to_anchor(&a.fact.subject),
        group: a.fact.group,
        seq: a.fact.seq.0,
        payload,
        p_milli: a.fact.conf.p_milli,
        basis: a.fact.basis,
        bind_gen: a.bind.generation,
        admitted_at_ms: now_ms,
        ttl_ms: a.fact.ttl_ms.map(u64::from),
    })
}

fn epoch_snapshot(states: &[(SourceId, SourceState)]) -> EpochSnapshot {
    let mut snap = EpochSnapshot::default();
    for (id, state) in states {
        let fs = match state {
            SourceState::Active(_) => Some(FuseState::Active),
            SourceState::Throttled(_) => Some(FuseState::Throttled),
            SourceState::Paused => Some(FuseState::Paused),
            SourceState::Detached { .. } => Some(FuseState::Detached),
            SourceState::Quarantined => Some(FuseState::Quarantined),
            SourceState::Revoked => Some(FuseState::Revoked),
            SourceState::Registered => None,
        };
        if let Some(fs) = fs {
            snap.set(*id, fs);
        }
    }
    snap
}

fn resolve() -> impl Fn(&AnchorId) -> Resolved {
    |a: &AnchorId| match a {
        AnchorId::Node(n) => Resolved {
            node: Some(*n),
            quality: BindQuality::Exact,
            generation: BindGen(1),
        },
        _ => Resolved::UNBOUND,
    }
}

struct FuseWorld {
    rt: SourceRuntime,
    sid: gorca_model::fact::SourceId,
    scope: gorca_fact_api::Scope,
    writer: TestWriter,
    side: SideTable,
    out: Vec<RuntimeEvent>,
    now: u64,
}

impl FuseWorld {
    fn new(class: SourceClass, tier: TrustTier, max_registers: u32) -> FuseWorld {
        let mut rt = SourceRuntime::new(RuntimeConfig::default());
        let d = first_party_descriptor("ext", class, AnchorKinds::ALL);
        let sid = rt
            .register_source(d, first_party_identity("ext", "peer"))
            .unwrap();
        let scope = scope_app(1);
        let mut g = grant(class, tier);
        g.max_registers = max_registers;
        g.max_port_entries = gorca_fact_api::derive_port_cap(max_registers);
        let mut out = Vec::new();
        rt.attach(sid, scope, g, 0, &mut out).unwrap();
        // The writer binds the node for this scope.
        let mut writer = TestWriter::default();
        writer.bind_node(node(scope.app, 1), scope, BindQuality::Unique, 1);
        let mut side = SideTable::with_cap(1 << 16);
        side.set_source(SourceInfo {
            id: sid,
            name: Arc::from("ext"),
            class,
            tier,
            kind_order: 0,
            grant: Grant::standard(),
        })
        .unwrap();
        FuseWorld {
            rt,
            sid,
            scope,
            writer,
            side,
            out,
            now: 0,
        }
    }

    fn offer_node_name(&mut self, seq: u64, name: &str, p_milli: u16, ttl: Option<u32>) {
        let f = name_fact(
            Subject::Node(node(self.scope.app, 1)),
            seq,
            name,
            p_milli,
            ttl,
        );
        self.rt
            .offer(self.sid, self.scope, f, self.now, &mut self.out);
    }

    fn pump(&mut self) -> SliceReport {
        let w = WriterKey::of(self.scope);
        self.rt.pump(
            w,
            &self.writer,
            SliceBudget::default(),
            self.now,
            &mut self.out,
        )
    }

    fn apply_side(&mut self) {
        let admitted: Vec<Admitted> = self
            .out
            .iter()
            .filter_map(|e| match e {
                RuntimeEvent::Admitted { admitted, .. } => Some((**admitted).clone()),
                _ => None,
            })
            .collect();
        for a in admitted {
            if let Some(f) = to_fact_in(self.sid, &a, self.now) {
                let _ = self.side.insert(f);
            }
        }
    }

    fn snapshot(&self) -> EpochSnapshot {
        epoch_snapshot(&[(
            self.sid,
            self.rt
                .state_of(self.sid, self.scope)
                .unwrap_or(SourceState::Registered),
        )])
    }
}

fn ctx(snapshot: &EpochSnapshot, clock_ms: u64) -> FuseCtx<'_> {
    FuseCtx {
        epoch: snapshot,
        clock_ms,
        vis_rev: &|_| 0,
        doc_rev: &|_| 0,
    }
}

#[test]
fn admitted_facts_reach_the_side_table_in_any_order() {
    let mk = |delivery: &[(&str, u64)]| {
        let mut w = FuseWorld::new(SourceClass::Inferred, TrustTier::T2FirstParty, 64);
        w.now = 100;
        for (name, seq) in delivery {
            // Offer and pump one at a time so the admission path sees each order.
            w.offer_node_name(*seq, name, 950, Some(10_000));
            w.pump();
        }
        w.apply_side();
        let snap = w.snapshot();
        let c = ctx(&snap, 100);
        let anchors = [AnchorId::Node(NodeIdx(1))];
        let ranked = w.side.ranked_for(NodeIdx(1), &anchors, &resolve(), &c);
        let entries: Vec<String> = ranked
            .view()
            .inferred()
            .iter()
            .map(|e| {
                format!(
                    "{:?} {:?} {:?}",
                    e.status(),
                    e.target(),
                    e.cand().map(gorca_fuse::FactCand::seq)
                )
            })
            .collect();
        (w.side.dump(), entries)
    };
    let canonical = mk(&[("first", 1), ("second", 2)]);
    let reversed = mk(&[("second", 2), ("first", 1)]);
    assert_eq!(
        canonical.0, reversed.0,
        "side table is a function of the set of facts"
    );
    assert_eq!(canonical.1, reversed.1);
    assert!(canonical.1.iter().any(|s| s.contains("Ok")));
}

#[test]
fn ttl_expiry_matches_the_side_table_index_and_validity_filter() {
    let mut w = FuseWorld::new(SourceClass::Inferred, TrustTier::T2FirstParty, 64);
    w.now = 100;
    w.offer_node_name(1, "Save", 950, Some(1_000));
    w.pump();
    w.apply_side();
    let anchor = AnchorId::Node(NodeIdx(1));
    let expiring = w.side.expiring(0, 1_100);
    assert_eq!(expiring, vec![anchor.clone()]);
    let snap = w.snapshot();
    let before = w.side.ranked_for(
        NodeIdx(1),
        std::slice::from_ref(&anchor),
        &resolve(),
        &ctx(&snap, 1_099),
    );
    assert_eq!(
        before
            .view()
            .inferred()
            .first()
            .map(gorca_fuse::side::Entry::status),
        Some(Status::Ok)
    );
    let at = w.side.ranked_for(
        NodeIdx(1),
        std::slice::from_ref(&anchor),
        &resolve(),
        &ctx(&snap, 1_100),
    );
    assert_eq!(
        at.view()
            .inferred()
            .first()
            .map(gorca_fuse::side::Entry::status),
        Some(Status::Expired)
    );
    w.now = 1_100;
    let tick = w.rt.tick(1_100, &mut w.out);
    assert_eq!(tick.expired, 1);
    assert!(
        w.out
            .iter()
            .any(|e| matches!(e, RuntimeEvent::Expired { .. }))
    );
}

#[test]
fn revocation_masks_immediately_and_equals_the_absent_table() {
    let mut w = FuseWorld::new(SourceClass::Inferred, TrustTier::T2FirstParty, 64);
    w.now = 10;
    w.offer_node_name(1, "Save", 950, Some(10_000));
    w.pump();
    w.apply_side();
    let anchor = AnchorId::Node(NodeIdx(1));
    let active = w.snapshot();
    let ok = w.side.ranked_for(
        NodeIdx(1),
        std::slice::from_ref(&anchor),
        &resolve(),
        &ctx(&active, 10),
    );
    assert_eq!(
        ok.view()
            .inferred()
            .first()
            .map(gorca_fuse::side::Entry::status),
        Some(Status::Ok)
    );

    let mut out = Vec::new();
    w.rt.user_revoke(w.sid, w.scope, 20, &mut out).unwrap();
    let revoke_event = out
        .iter()
        .find_map(|e| match e {
            RuntimeEvent::Epoch {
                message,
                state,
                refocus,
                purge,
            } if *state == SourceState::Revoked => Some((message.kind, *refocus, *purge)),
            _ => None,
        })
        .expect("revoke epoch event");
    assert_eq!(revoke_event, (MaskKind::Revoke, true, true));
    let revoked_snap = epoch_snapshot(&[(w.sid, SourceState::Revoked)]);
    let masked = w.side.ranked_for(
        NodeIdx(1),
        std::slice::from_ref(&anchor),
        &resolve(),
        &ctx(&revoked_snap, 20),
    );
    assert_eq!(
        masked
            .view()
            .inferred()
            .first()
            .map(gorca_fuse::side::Entry::status),
        Some(Status::Masked)
    );
    // F14 equivalence at the side table: revoking leaves no OK candidate, the same as no source.
    let empty = SideTable::with_cap(16);
    let empty_rank = empty.ranked_for(
        NodeIdx(1),
        std::slice::from_ref(&anchor),
        &resolve(),
        &ctx(&revoked_snap, 20),
    );
    assert!(empty_rank.view().inferred().is_empty());
    assert!(
        masked
            .view()
            .inferred()
            .iter()
            .all(|e| e.status() != Status::Ok)
    );
    // Purging returns the anchors the writer must re-fuse and removes the registers.
    let released = w.side.release_source(w.sid);
    assert_eq!(released, vec![anchor]);
    assert!(w.side.is_empty());
}

#[test]
fn flood_of_one_source_leaves_another_sources_registers_unchanged() {
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let scope = scope_app(1);
    let sid_a = rt
        .register_source(
            first_party_descriptor("flood", SourceClass::Secondary, AnchorKinds::ALL),
            first_party_identity("flood", "peer-a"),
        )
        .unwrap();
    let sid_b = rt
        .register_source(
            first_party_descriptor("good", SourceClass::Inferred, AnchorKinds::ALL),
            first_party_identity("good", "peer-b"),
        )
        .unwrap();
    let mut ga = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    ga.rate = gorca_fact_api::TokenBucket::new(16, 0);
    ga.max_registers = 8;
    ga.max_port_entries = gorca_fact_api::derive_port_cap(8);
    let mut gb = grant(SourceClass::Inferred, TrustTier::T2FirstParty);
    gb.max_registers = 64;
    gb.max_port_entries = gorca_fact_api::derive_port_cap(64);
    let mut out = Vec::new();
    rt.attach(sid_a, scope, ga, 0, &mut out).unwrap();
    rt.attach(sid_b, scope, gb, 0, &mut out).unwrap();
    let mut writer = TestWriter::default();
    for local in 1..=8 {
        writer.bind_node(node(scope.app, local), scope, BindQuality::Unique, 1);
    }
    let w = WriterKey::of(scope);

    // Source B: one good fact.
    let mut ob = Vec::new();
    rt.offer(
        sid_b,
        scope,
        name_fact(
            Subject::Node(node(scope.app, 1)),
            1,
            "Good",
            950,
            Some(5_000),
        ),
        0,
        &mut ob,
    );
    rt.pump(w, &writer, SliceBudget::default(), 0, &mut ob);
    let b_before: Vec<_> = ob
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::Admitted {
                source, admitted, ..
            } if *source == sid_b => {
                Some((*source, admitted.fact.seq, admitted.fact.subject.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(b_before.len(), 1);

    // Source A: a flood far above its bucket and register caps.
    let mut oa = Vec::new();
    for i in 0..200u64 {
        let local = 1 + (i % 6);
        let f = name_fact(
            Subject::Node(node(scope.app, local)),
            i + 1,
            "flood",
            950,
            None,
        );
        rt.offer(sid_a, scope, f, 0, &mut oa);
        rt.pump(w, &writer, SliceBudget::default(), 0, &mut oa);
    }
    for _ in 0..20 {
        rt.tick(0, &mut oa);
    }
    let a_admitted = oa
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::Admitted { source, .. } if *source == sid_a))
        .count();
    assert!(
        a_admitted <= 64,
        "rate/cap bound source A admission: {a_admitted}"
    );
    let ha = rt
        .health()
        .into_iter()
        .find(|x| x.source == sid_a)
        .expect("source A health");
    assert!(
        ha.registers <= 8,
        "register cap bounds source A registers: {}",
        ha.registers
    );
    assert!(matches!(
        rt.state_of(sid_a, scope),
        Some(SourceState::Throttled(_))
    ));
    assert!(matches!(
        rt.state_of(sid_b, scope),
        Some(SourceState::Active(_))
    ));
    // B never appears in any state/epoch/notice event caused by A's flood, and its registers
    // are still the single fact it admitted.
    assert!(
        !oa.iter()
            .any(|e| matches!(e, RuntimeEvent::Admitted { source, .. } if *source == sid_b))
    );
    let h = rt.health();
    let hb = h.iter().find(|x| x.source == sid_b).unwrap();
    assert_eq!(hb.registers, 1);
    assert_eq!(hb.metrics.admitted, 1);
}
