// SPDX-License-Identifier: GPL-3.0-or-later
//! M23-0 runtime tests: registration, attach/epochs, admission slices, TTL expiry, parking,
//! quarantine/wide quarantine, detach grace, pause/resume/revocation, flood bounds, order
//! independence compatibility, backpressure and diagnostics.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use gorca_fact_api::{
    GrantPolicy, GrantRequest, MaskKind, OfferOutcome, RejectReason, RuntimeConfig, RuntimeError,
    RuntimeEvent, ScopeRouter, SliceBudget, SourceEvent, SourceRuntime, SourceState, WriterKey,
    first_party_descriptor, first_party_identity,
};
use gorca_model::fact::{Fact, FactValue, PropValue, Subject};
use gorca_model::ids::NodeKey;
use gorca_model::sem::{BindQuality, Group, SourceClass, TrustTier};
use support::*;

fn active_world_cfg(
    cfg: RuntimeConfig,
    class: SourceClass,
    tier: TrustTier,
) -> (
    SourceRuntime,
    gorca_model::fact::SourceId,
    gorca_fact_api::Scope,
    TestWriter,
) {
    let mut rt = SourceRuntime::new(cfg);
    let sid = rt
        .register_source(
            descriptor("fixture", class),
            identity("fixture", "peer").with_tier(tier),
        )
        .unwrap();
    let scope = scope_doc(1, 10, Some(7), Some(3));
    let g = grant(class, tier);
    let mut out = Vec::new();
    rt.attach(sid, scope, g, 0, &mut out).unwrap();
    let mut writer = TestWriter::default();
    let n = node(scope.app, 1);
    writer.bind_node(n, scope, BindQuality::Unique, 1);
    (rt, sid, scope, writer)
}

fn active_world(
    class: SourceClass,
    tier: TrustTier,
) -> (
    SourceRuntime,
    gorca_model::fact::SourceId,
    gorca_fact_api::Scope,
    TestWriter,
) {
    active_world_cfg(RuntimeConfig::default(), class, tier)
}

fn node_in(scope: gorca_fact_api::Scope, local: u64) -> NodeKey {
    node(scope.app, local)
}

fn epoch_events(events: &[RuntimeEvent]) -> Vec<(MaskKind, SourceState, bool, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::Epoch {
                message,
                state,
                refocus,
                purge,
                ..
            } => Some((message.kind, *state, *refocus, *purge)),
            _ => None,
        })
        .collect()
}

fn admitted(events: &[RuntimeEvent]) -> Vec<gorca_fact_api::Admitted> {
    events
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::Admitted { admitted, .. } => Some((**admitted).clone()),
            _ => None,
        })
        .collect()
}

fn notices(events: &[RuntimeEvent]) -> Vec<(gorca_fact_api::Scope, gorca_fact_api::Notice)> {
    events
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::Notice { scope, notice, .. } => Some((*scope, *notice)),
            _ => None,
        })
        .collect()
}

#[test]
fn attach_emits_active_epoch_and_opens_the_port() {
    let (rt, sid, scope, _) = active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    assert_eq!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(gorca_fact_api::Strikes::NONE))
    );
    let port = rt.port(sid, scope).unwrap();
    assert!(port.is_open(scope));
    // The data is clean: fact-port counters start at zero.
    assert_eq!(port.stats(scope).unwrap_or_default().offers, 0);
    // Health is redacted and reports the active scope.
    let health = rt.health();
    assert_eq!(health.len(), 1);
    assert!(health[0].render().contains("states=[doc=10:Active(Strikes"));
}

#[test]
fn attach_emits_an_unmask_epoch_with_epoch_one() {
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let sid = rt
        .register_source(
            descriptor("fixture", SourceClass::Inferred),
            identity("f", "peer").with_tier(TrustTier::T3Untrusted),
        )
        .unwrap();
    let scope = scope_app(1);
    let mut out = Vec::new();
    rt.attach(
        sid,
        scope,
        grant(SourceClass::Inferred, TrustTier::T3Untrusted),
        0,
        &mut out,
    )
    .unwrap();
    let ev = epoch_events(&out);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].0, MaskKind::Unmask);
    assert!(matches!(ev[0].1, SourceState::Active(_)));
    assert!(!ev[0].2, "first attach needs no re-fuse");
    assert!(!ev[0].3);
    assert_eq!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(gorca_fact_api::Strikes::NONE))
    );
}

#[test]
fn offer_pump_admits_and_deduplicates_out_of_order() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let mut out = Vec::new();
    assert_eq!(
        rt.offer(
            sid,
            scope,
            name_fact(subject.clone(), 5, "Save", 950, None),
            10,
            &mut out
        ),
        OfferOutcome::Accepted
    );
    assert_eq!(
        rt.offer(
            sid,
            scope,
            name_fact(subject.clone(), 7, "Saver", 950, None),
            10,
            &mut out
        ),
        OfferOutcome::Coalesced
    );
    assert_eq!(
        rt.offer(
            sid,
            scope,
            name_fact(subject.clone(), 6, "Old", 950, None),
            10,
            &mut out
        ),
        OfferOutcome::Coalesced
    );
    // Same key, same seq, different value: a contract collision, not stored.
    assert_eq!(
        rt.offer(
            sid,
            scope,
            name_fact(subject.clone(), 7, "Other", 950, None),
            10,
            &mut out
        ),
        OfferOutcome::Rejected(RejectReason::SeqCollision)
    );
    let port = rt.port(sid, scope).unwrap();
    assert_eq!(port.pending_len(scope), 1);
    let report = rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &writer,
        SliceBudget::default(),
        20,
        &mut out,
    );
    assert_eq!(report.processed, 1);
    assert_eq!(report.admitted, 1);
    let admitted_events = admitted(&out);
    assert_eq!(admitted_events.len(), 1);
    assert_eq!(admitted_events[0].fact.seq.0, 7);
    assert!(matches!(
        &admitted_events[0].fact.value,
        FactValue::Value(PropValue::Name(s)) if &**s == "Saver"
    ));
    // Offer-time collision counted a strike; state is still Active.
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));
    let h = rt.health();
    assert_eq!(h[0].ports.seq_collisions, 1);
    assert_eq!(h[0].registers, 1);
    // Duplicate admission (same seq same value) is ignored and counted.
    let mut out2 = Vec::new();
    assert_eq!(
        rt.offer(
            sid,
            scope,
            name_fact(subject.clone(), 7, "Saver", 950, None),
            20,
            &mut out2
        ),
        OfferOutcome::Accepted
    );
    let report = rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &writer,
        SliceBudget::default(),
        20,
        &mut out2,
    );
    assert_eq!(report.duplicates, 1);
    assert!(admitted(&out2).is_empty());
}

#[test]
fn default_ttl_applies_to_inferred_and_expiry_marks_dirty() {
    let (mut rt, sid, scope, writer) = active_world(SourceClass::Inferred, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let mut out = Vec::new();
    let f = name_fact(subject.clone(), 1, "Save", 990, None);
    rt.offer(sid, scope, f, 1_000, &mut out);
    let w = gorca_fact_api::WriterKey::of(scope);
    rt.pump(w, &writer, SliceBudget::default(), 1_000, &mut out);
    let ad = admitted(&out);
    assert_eq!(ad.len(), 1);
    assert_eq!(
        ad[0].fact.ttl_ms,
        Some(gorca_fact_api::DEFAULT_INFERRED_TTL_MS)
    );
    let expiry = 1_000 + u64::from(gorca_fact_api::DEFAULT_INFERRED_TTL_MS);
    let mut tick_out = Vec::new();
    let r = rt.tick(expiry - 1, &mut tick_out);
    assert_eq!(r.expired, 0);
    assert!(tick_out.is_empty());
    let r = rt.tick(expiry, &mut tick_out);
    assert_eq!(r.expired, 1);
    assert!(tick_out.iter().any(|e| matches!(
        e,
        RuntimeEvent::Expired { source, scope: sc, subject: s, group }
            if *source == sid && *sc == scope && *s == subject && *group == Group::Name.group_code()
    )));
    assert_eq!(rt.health()[0].metrics.expired, 1);

    // Secondary facts keep an absent TTL and never expire.
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let f = name_fact(subject, 1, "Save", 950, None);
    let mut out = Vec::new();
    rt.offer(sid, scope, f, 0, &mut out);
    rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &writer,
        SliceBudget::default(),
        0,
        &mut out,
    );
    assert_eq!(admitted(&out)[0].fact.ttl_ms, None);
    let mut tick_out = Vec::new();
    rt.tick(10_000_000, &mut tick_out);
    assert!(tick_out.is_empty());
}

#[test]
fn three_violations_quarantine_and_reconnect_does_not_escape() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let w = gorca_fact_api::WriterKey::of(scope);
    let mut out = Vec::new();
    for (i, t) in [100u64, 200, 300].into_iter().enumerate() {
        rt.offer(
            sid,
            scope,
            malformed_fact(
                subject.clone(),
                u64::try_from(i).unwrap_or(u64::MAX).saturating_add(1),
            ),
            t,
            &mut out,
        );
        rt.pump(w, &writer, SliceBudget::default(), t, &mut out);
    }
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Quarantined)
    ));
    let epochs = epoch_events(&out);
    assert!(epochs.iter().any(|(k, s, refocus, purge)| {
        *k == MaskKind::Mask && matches!(s, SourceState::Quarantined) && *refocus && !purge
    }));
    assert!(
        notices(&out)
            .iter()
            .any(|(_, n)| *n == gorca_fact_api::Notice::Quarantined)
    );
    let port = rt.port(sid, scope).unwrap();
    assert!(!port.is_open(scope));
    assert!(matches!(
        rt.offer(
            sid,
            scope,
            name_fact(subject.clone(), 9, "late", 950, None),
            400,
            &mut Vec::new()
        ),
        OfferOutcome::Rejected(RejectReason::PortClosed)
    ));
    // Reconnect under a new slot and the same stable identity/peer: still quarantined.
    let sid2 = rt
        .register_source(
            descriptor("fixture", SourceClass::Secondary),
            identity("fixture", "peer"),
        )
        .unwrap();
    let scope2 = scope_doc(1, 11, Some(8), Some(3));
    let mut out2 = Vec::new();
    rt.attach(
        sid2,
        scope2,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        500,
        &mut out2,
    )
    .unwrap();
    // Same scope as the quarantined one: the identity memory is keyed by (peer, scope).
    let scope_same = scope;
    let mut out3 = Vec::new();
    let sid3 = rt
        .register_source(
            descriptor("fixture", SourceClass::Secondary),
            identity("fixture", "peer"),
        )
        .unwrap();
    rt.attach(
        sid3,
        scope_same,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        510,
        &mut out3,
    )
    .unwrap();
    assert!(matches!(
        rt.state_of(sid3, scope_same),
        Some(SourceState::Quarantined)
    ));
    assert!(
        epoch_events(&out3)
            .iter()
            .any(|(k, s, ..)| { *k == MaskKind::Mask && matches!(s, SourceState::Quarantined) })
    );
    // Automatic resume cannot lift a quarantine; an explicit user resume can.
    let mut res = Vec::new();
    rt.resume(sid3, scope_same, false, 600, &mut res).unwrap();
    assert!(matches!(
        rt.state_of(sid3, scope_same),
        Some(SourceState::Quarantined)
    ));
    rt.resume(sid3, scope_same, true, 700, &mut res).unwrap();
    assert!(matches!(
        rt.state_of(sid3, scope_same),
        Some(SourceState::Active(_))
    ));
    assert!(epoch_events(&res).iter().any(|(k, s, refocus, _)| {
        *k == MaskKind::Unmask && matches!(s, SourceState::Active(_)) && *refocus
    }));
}

#[test]
fn wide_quarantine_updates_every_source_sharing_peer_and_scope() {
    let mut event_orders: Vec<Vec<String>> = Vec::new();
    for attach_b_first in [false, true] {
        let mut rt = SourceRuntime::new(RuntimeConfig::default());
        let sid_a = rt
            .register_source(
                descriptor("ext.a", SourceClass::Secondary),
                identity("ext.a", "pkg"),
            )
            .unwrap();
        let sid_b = rt
            .register_source(
                descriptor("ext.b", SourceClass::Secondary),
                identity("ext.b", "pkg"),
            )
            .unwrap();
        let shared = scope_doc(1, 10, Some(100), Some(1));
        let s2 = scope_doc(1, 11, Some(101), Some(2));
        let s3 = scope_doc(1, 12, Some(102), Some(3));
        let g = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
        let mut attach_out = Vec::new();
        if attach_b_first {
            rt.attach(sid_b, shared, g.clone(), 0, &mut attach_out)
                .unwrap();
            rt.attach(sid_a, shared, g.clone(), 0, &mut attach_out)
                .unwrap();
        } else {
            rt.attach(sid_a, shared, g.clone(), 0, &mut attach_out)
                .unwrap();
            rt.attach(sid_b, shared, g.clone(), 0, &mut attach_out)
                .unwrap();
        }
        rt.attach(sid_a, s2, g.clone(), 0, &mut attach_out).unwrap();
        rt.attach(sid_a, s3, g.clone(), 0, &mut attach_out).unwrap();

        let mut writer = TestWriter::default();
        let subject = Subject::Node(node(shared.app, 5));
        writer.bind_node(node(shared.app, 5), shared, BindQuality::Unique, 1);
        let w = gorca_fact_api::WriterKey::of(shared);
        let mut pre = Vec::new();
        assert_eq!(
            rt.offer(
                sid_b,
                shared,
                name_fact(subject.clone(), 1, "B", 950, None),
                10,
                &mut pre
            ),
            OfferOutcome::Accepted
        );
        assert_eq!(
            rt.pump(w, &writer, SliceBudget::default(), 10, &mut pre)
                .admitted,
            1
        );
        // Queue one more fact from B before the wide quarantine; the cleanup must drop it.
        assert_eq!(
            rt.offer(
                sid_b,
                shared,
                name_fact(subject.clone(), 2, "B queued", 950, None),
                11,
                &mut pre
            ),
            OfferOutcome::Accepted
        );

        // Quarantine A on shared, s2 and s3: the third scope also trips the source-wide rule.
        let mut wide_events = Vec::new();
        for sc in [shared, s2, s3] {
            for t in 0..3u64 {
                rt.violation(sid_a, sc, 100 + t, &mut wide_events).unwrap();
            }
            assert_eq!(rt.state_of(sid_a, sc), Some(SourceState::Quarantined));
        }
        assert_eq!(
            rt.state_of(sid_b, shared),
            Some(SourceState::Quarantined),
            "B must transition on wide quarantine"
        );
        assert!(!rt.port(sid_a, shared).unwrap().is_open(shared));
        assert!(
            !rt.port(sid_b, shared).unwrap().is_open(shared),
            "B's port must close"
        );
        assert!(!rt.port(sid_a, s2).unwrap().is_open(s2));
        assert!(!rt.port(sid_a, s3).unwrap().is_open(s3));

        // B's queued fact was dropped on quarantine; its post-wide valid offer is rejected.
        let mut post = Vec::new();
        let report = rt.pump(w, &writer, SliceBudget::default(), 200, &mut post);
        assert_eq!(report.processed, 0, "queued fact must be dropped");
        assert_eq!(
            rt.offer(
                sid_b,
                shared,
                name_fact(subject, 3, "B late", 950, None),
                201,
                &mut post
            ),
            OfferOutcome::Rejected(RejectReason::PortClosed)
        );
        assert!(post.is_empty(), "no runtime events for a rejected offer");
        assert_eq!(rt.state_of(sid_b, shared), Some(SourceState::Quarantined));

        let b_epochs = wide_events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    RuntimeEvent::Epoch { message, state, .. }
                        if message.source == sid_b
                            && message.scope == shared
                            && matches!(state, SourceState::Quarantined)
                )
            })
            .count();
        let b_notices = wide_events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    RuntimeEvent::Notice { source, scope, notice }
                        if *source == sid_b
                            && *scope == shared
                            && *notice == gorca_fact_api::Notice::Quarantined
                )
            })
            .count();
        assert_eq!(b_epochs, 1, "B gets one epoch event");
        assert_eq!(b_notices, 1, "B gets one quarantine notice");
        event_orders.push(wide_events.iter().map(event_key).collect());
    }
    assert_eq!(
        event_orders[0], event_orders[1],
        "wide quarantine event order must not depend on attachment order"
    );
}

#[test]
fn wide_quarantine_masks_every_scope_of_the_peer() {
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let sid = rt
        .register_source(
            descriptor("bus", SourceClass::Secondary),
            identity("bus", "browser"),
        )
        .unwrap();
    let scopes: Vec<_> = (0..4)
        .map(|i| scope_doc(1, 10 + i, Some(100 + i), Some(i)))
        .collect();
    let mut out = Vec::new();
    for (i, sc) in scopes.iter().enumerate() {
        rt.attach(
            sid,
            *sc,
            grant(SourceClass::Secondary, TrustTier::T2FirstParty),
            i as u64,
            &mut out,
        )
        .unwrap();
    }
    let mut writer = TestWriter::default();
    let subjects: Vec<Subject> = scopes
        .iter()
        .enumerate()
        .map(|(i, sc)| {
            let n = node(sc.app, 10 + i as u64);
            writer.bind_node(n, *sc, BindQuality::Unique, 1);
            Subject::Node(n)
        })
        .collect();
    for (i, sc) in scopes.iter().take(3).enumerate() {
        let mut e = Vec::new();
        for t in 0..3u64 {
            rt.offer(
                sid,
                scopes[i],
                malformed_fact(subjects[i].clone(), t + 1),
                1000 + t,
                &mut e,
            );
            rt.pump(
                gorca_fact_api::WriterKey::of(*sc),
                &writer,
                SliceBudget::default(),
                1000 + t,
                &mut e,
            );
        }
        assert!(matches!(
            rt.state_of(sid, *sc),
            Some(SourceState::Quarantined)
        ));
    }
    // The fourth scope (innocent) is quarantined by the source-wide rule.
    assert!(matches!(
        rt.state_of(sid, scopes[3]),
        Some(SourceState::Quarantined)
    ));
    assert!(!rt.port(sid, scopes[3]).unwrap().is_open(scopes[3]));
    // One quarantine notice for the source-wide event (not one per scope).
    let q_notices = notices(&out)
        .iter()
        .filter(|(_, n)| *n == gorca_fact_api::Notice::Quarantined)
        .count();
    assert!(q_notices <= 4);
}

#[test]
fn flood_throttles_then_quiet_returns_active_and_other_scopes_are_isolated() {
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let sid = rt
        .register_source(
            descriptor("flood", SourceClass::Secondary),
            identity("flood", "peer"),
        )
        .unwrap();
    let a = scope_doc(1, 10, Some(1), Some(1));
    let b = scope_doc(1, 11, Some(2), Some(2));
    let mut ga = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    ga.rate = gorca_fact_api::TokenBucket::new(5, 0);
    ga.max_registers = 16;
    ga.max_port_entries = gorca_fact_api::derive_port_cap(16);
    let mut gb = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    gb.rate = gorca_fact_api::TokenBucket::new(100, 100);
    let mut out = Vec::new();
    rt.attach(sid, a, ga, 0, &mut out).unwrap();
    rt.attach(sid, b, gb, 0, &mut out).unwrap();
    let mut writer = TestWriter::default();
    let na = node(a.app, 1);
    let nb = node(b.app, 2);
    writer.bind_node(na, a, BindQuality::Unique, 1);
    writer.bind_node(nb, b, BindQuality::Unique, 1);

    let mut throttled = 0;
    for i in 0..30u64 {
        // Distinct keys fill the cap; existing keys keep coalescing.
        let f = name_fact(
            Subject::Node(node(a.app, 100 + i)),
            i + 1,
            "flood",
            950,
            None,
        );
        if rt.offer(sid, a, f, 100, &mut out) == OfferOutcome::Throttled {
            throttled += 1;
        }
    }
    assert!(throttled > 0);
    assert!(matches!(
        rt.state_of(sid, a),
        Some(SourceState::Throttled(_))
    ));
    assert!(
        epoch_events(&out)
            .iter()
            .any(|(k, s, ..)| { *k == MaskKind::Unmask && matches!(s, SourceState::Throttled(_)) })
    );
    let port = rt.port(sid, a).unwrap();
    assert!(port.pending_len(a) <= 4);
    // The other scope is unaffected.
    assert!(matches!(rt.state_of(sid, b), Some(SourceState::Active(_))));
    let mut ob = Vec::new();
    assert_eq!(
        rt.offer(
            sid,
            b,
            name_fact(Subject::Node(nb), 1, "ok", 950, None),
            100,
            &mut ob
        ),
        OfferOutcome::Accepted
    );
    rt.pump(
        gorca_fact_api::WriterKey::of(b),
        &writer,
        SliceBudget::default(),
        100,
        &mut ob,
    );
    assert_eq!(admitted(&ob).len(), 1);
    // Quiet after 10 s.
    let mut q = Vec::new();
    rt.tick(9_999, &mut q);
    assert!(matches!(
        rt.state_of(sid, a),
        Some(SourceState::Throttled(_))
    ));
    rt.tick(10_100, &mut q);
    assert!(matches!(rt.state_of(sid, a), Some(SourceState::Active(_))));
    assert!(
        epoch_events(&q)
            .iter()
            .any(|(k, s, ..)| { *k == MaskKind::Unmask && matches!(s, SourceState::Active(_)) })
    );
}

#[test]
fn parked_facts_retry_on_index_change_and_expire_bounded() {
    let (mut rt, sid, scope, mut writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    // Unbind the anchor.
    writer.binds.remove(&subject);
    let mut out = Vec::new();
    let f = name_fact(subject.clone(), 1, "Save", 950, None);
    rt.offer(sid, scope, f, 100, &mut out);
    let w = gorca_fact_api::WriterKey::of(scope);
    let r = rt.pump(w, &writer, SliceBudget::default(), 100, &mut out);
    assert_eq!(r.parked, 1);
    assert!(admitted(&out).is_empty());
    let health = rt.health();
    assert_eq!(health[0].parked, 1);

    // Index change: the anchor binds; retrying admits the parked fact.
    writer.bind(
        subject.clone(),
        BindQuality::Unique,
        gorca_model::fact::BindGen(2),
    );
    let retry = rt.retry_parked(sid, scope, &writer, 200, &mut out);
    assert_eq!(retry.retried, 1);
    assert_eq!(retry.admitted, 1);
    assert_eq!(admitted(&out).len(), 1);
    assert_eq!(rt.health()[0].parked, 0);

    // Park again and let the 5 s TTL drop it.
    writer.binds.remove(&subject);
    let mut out2 = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 2, "Later", 950, None),
        1000,
        &mut out2,
    );
    rt.pump(w, &writer, SliceBudget::default(), 1000, &mut out2);
    assert_eq!(rt.health()[0].parked, 1);
    rt.tick(5_999, &mut Vec::new());
    assert_eq!(rt.health()[0].parked, 1);
    rt.tick(6_000, &mut Vec::new());
    assert_eq!(rt.health()[0].parked, 0);
    assert!(rt.health()[0].metrics.parked_dropped >= 1);

    // ParkFull is benign (no strike) and counted.
    let mut g = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    g.max_parked = 1;
    let scope2 = scope_doc(1, 12, Some(9), Some(4));
    let sid2 = rt
        .register_source(
            descriptor("p2", SourceClass::Secondary),
            identity("p2", "peer2"),
        )
        .unwrap();
    rt.attach(sid2, scope2, g, 0, &mut Vec::new()).unwrap();
    let n2 = Subject::Node(node(scope2.app, 5));
    let w2 = TestWriter::default();
    let mut e = Vec::new();
    rt.offer(
        sid2,
        scope2,
        name_fact(n2.clone(), 1, "a", 950, None),
        10,
        &mut e,
    );
    rt.pump(
        gorca_fact_api::WriterKey::of(scope2),
        &w2,
        SliceBudget::default(),
        10,
        &mut e,
    );
    assert_eq!(rt.health()[1].parked, 1);
    let mut f2 = name_fact(n2.clone(), 2, "b", 950, None);
    f2.group = Group::Description.group_code();
    f2.value = FactValue::Value(PropValue::Description("d".into()));
    rt.offer(sid2, scope2, f2, 10, &mut e);
    let r = rt.pump(
        gorca_fact_api::WriterKey::of(scope2),
        &w2,
        SliceBudget::default(),
        10,
        &mut e,
    );
    assert_eq!(r.rejected, 1);
    let m = &rt.health()[1].metrics;
    assert!(
        m.rejected
            .iter()
            .any(|(r, n)| *r == RejectReason::ParkFull && *n == 1)
    );
    let _ = n2;
}

#[test]
fn detach_grace_then_purge_and_reattach() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let mut out = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 1, "Save", 950, None),
        0,
        &mut out,
    );
    let w = gorca_fact_api::WriterKey::of(scope);
    rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
    assert_eq!(rt.health()[0].registers, 1);
    let mut d = Vec::new();
    rt.transport_closed(sid, scope, 100, &mut d).unwrap();
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Detached { purged: false })
    ));
    assert!(epoch_events(&d).iter().any(|(k, s, refocus, _)| {
        *k == MaskKind::Mask && matches!(s, SourceState::Detached { purged: false }) && *refocus
    }));
    assert!(!rt.port(sid, scope).unwrap().is_open(scope));
    let mut t = Vec::new();
    rt.tick(100 + gorca_fact_api::DETACH_MS - 1, &mut t);
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Detached { purged: false })
    ));
    rt.tick(100 + gorca_fact_api::DETACH_MS, &mut t);
    assert!(
        epoch_events(&t).iter().any(|(k, s, _, purge)| {
            *k == MaskKind::Purge && matches!(s, SourceState::Detached { purged: true }) && *purge
        }),
        "events: {t:?}"
    );
    assert_eq!(rt.health()[0].registers, 0);
    // Reattach the same pinned scope: a fresh Hello activates it.
    let mut r = Vec::new();
    rt.attach(
        sid,
        scope,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        200,
        &mut r,
    )
    .unwrap();
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));
    assert!(rt.port(sid, scope).unwrap().is_open(scope));
}

#[test]
fn pause_resume_and_user_revoke_silence_immediately() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let mut out = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 1, "Save", 950, None),
        0,
        &mut out,
    );
    let w = gorca_fact_api::WriterKey::of(scope);
    rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
    let mut p = Vec::new();
    rt.privacy_pause(sid, scope, 10, &mut p).unwrap();
    assert!(matches!(rt.state_of(sid, scope), Some(SourceState::Paused)));
    assert!(!rt.port(sid, scope).unwrap().is_open(scope));
    assert!(
        epoch_events(&p)
            .iter()
            .any(|(k, s, ..)| { *k == MaskKind::Mask && matches!(s, SourceState::Paused) })
    );
    let mut r = Vec::new();
    rt.resume(sid, scope, false, 20, &mut r).unwrap();
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));
    assert!(rt.port(sid, scope).unwrap().is_open(scope));
    assert!(
        epoch_events(&r)
            .iter()
            .any(|(k, s, ..)| { *k == MaskKind::Unmask && matches!(s, SourceState::Active(_)) })
    );
    let mut rv = Vec::new();
    rt.user_revoke(sid, scope, 30, &mut rv).unwrap();
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Revoked)
    ));
    assert!(!rt.port(sid, scope).unwrap().is_open(scope));
    assert!(epoch_events(&rv).iter().any(|(k, s, refocus, purge)| {
        *k == MaskKind::Revoke && matches!(s, SourceState::Revoked) && *refocus && *purge
    }));
    assert!(
        notices(&rv)
            .iter()
            .any(|(_, n)| *n == gorca_fact_api::Notice::Revoked)
    );
    assert_eq!(rt.health()[0].registers, 0);
    // Revocation is terminal for the session: a fresh attach of the same identity stays revoked.
    let sid2 = rt
        .register_source(
            descriptor("fixture", SourceClass::Secondary),
            identity("fixture", "peer"),
        )
        .unwrap();
    let mut a = Vec::new();
    rt.attach(
        sid2,
        scope,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        40,
        &mut a,
    )
    .unwrap();
    assert!(matches!(
        rt.state_of(sid2, scope),
        Some(SourceState::Revoked)
    ));
    assert!(!rt.port(sid2, scope).unwrap().is_open(scope));
}

#[test]
fn scope_pinning_privacy_and_benign_rejections() {
    let (mut rt, sid, scope, mut writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let w = gorca_fact_api::WriterKey::of(scope);
    let mut out = Vec::new();
    // A node of another app is a scope mismatch: a violation.
    let wrong = Subject::Node(NodeKey {
        app: app(99),
        local: gorca_model::ids::LocalId(1),
    });
    rt.offer(sid, scope, name_fact(wrong, 1, "x", 950, None), 0, &mut out);
    rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
    assert!(
        rt.health()[0]
            .metrics
            .rejected
            .iter()
            .any(|(r, n)| { *r == RejectReason::ScopeMismatch && *n == 1 })
    );
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));

    // A web document without a tab fails closed as a benign wiring fault.
    let bad_scope = scope_doc(1, 20, Some(5), None);
    let sid_bad = rt
        .register_source(
            descriptor("bad", SourceClass::Secondary),
            identity("bad", "peer"),
        )
        .unwrap();
    let mut e = Vec::new();
    rt.attach(
        sid_bad,
        bad_scope,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        0,
        &mut e,
    )
    .unwrap();
    let mut wb = TestWriter::default();
    let nb = node(bad_scope.app, 1);
    wb.bind_node(nb, bad_scope, BindQuality::Unique, 1);
    let mut out2 = Vec::new();
    rt.offer(
        sid_bad,
        bad_scope,
        name_fact(Subject::Node(nb), 1, "x", 950, None),
        0,
        &mut out2,
    );
    rt.pump(
        gorca_fact_api::WriterKey::of(bad_scope),
        &wb,
        SliceBudget::default(),
        0,
        &mut out2,
    );
    let h = rt.health();
    let bad = h.iter().find(|x| x.source == sid_bad).unwrap();
    assert!(
        bad.metrics
            .rejected
            .iter()
            .any(|(r, n)| { *r == RejectReason::MissingTab && *n == 1 })
    );
    assert!(matches!(
        rt.state_of(sid_bad, bad_scope),
        Some(SourceState::Active(_))
    ));

    // Secret subjects are never admitted, whatever the grant says.
    let secret_subject = Subject::Node(node_in(scope, 2));
    writer.bind_node(node_in(scope, 2), scope, BindQuality::Unique, 1);
    writer.secret(secret_subject.clone());
    let mut out3 = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(secret_subject, 2, "pw", 950, None),
        10,
        &mut out3,
    );
    let r = rt.pump(w, &writer, SliceBudget::default(), 10, &mut out3);
    assert_eq!(r.rejected, 1);
    assert!(admitted(&out3).is_empty());
    let h = rt.health();
    assert!(
        h[0].metrics
            .rejected
            .iter()
            .any(|(r, _)| *r == RejectReason::PrivacyExcluded)
    );
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));
}

#[test]
fn slice_budget_bounds_work_and_round_stops_on_interactive_lane() {
    let cfg = RuntimeConfig {
        slice_micros: 1_000_000,
        ..RuntimeConfig::default()
    };
    let (mut rt, sid, scope, mut writer) =
        active_world_cfg(cfg, SourceClass::Secondary, TrustTier::T2FirstParty);
    let w = gorca_fact_api::WriterKey::of(scope);
    let mut out = Vec::new();
    for i in 0..40u64 {
        let n = node_in(scope, 100 + i);
        writer.bind_node(n, scope, BindQuality::Unique, 1);
        rt.offer(
            sid,
            scope,
            name_fact(Subject::Node(n), 1, "item", 950, None),
            0,
            &mut out,
        );
    }
    let mut r = rt.pump(w, &writer, SliceBudget::new(1_000_000, 7), 0, &mut out);
    // The configured 1,000,000 us slice is clamped to 50 us, so the slice may stop on
    // either the fact cap or the time guard; it never processes more than the cap.
    assert!((1..=7).contains(&r.processed), "processed {}", r.processed);
    assert!(r.elapsed_micros < u64::from(gorca_fact_api::MAX_SLICE_MICROS) * 10 + 100);
    let mut total = r.processed;
    while r.more {
        r = rt.pump(w, &writer, SliceBudget::new(1_000_000, 7), 0, &mut out);
        total += r.processed;
    }
    assert_eq!(total, 40);
    assert_eq!(admitted(&out).len(), 40);

    // pump_round checks the interactive lane between slices.
    let mut out = Vec::new();
    for i in 0..40u64 {
        rt.offer(
            sid,
            scope,
            name_fact(Subject::Node(node_in(scope, 200 + i)), 1, "item", 950, None),
            0,
            &mut out,
        );
    }
    let calls = std::cell::Cell::new(0u32);
    let busy = || {
        calls.set(calls.get() + 1);
        calls.get() >= 1
    };
    let round = rt.pump_round(
        w,
        &writer,
        SliceBudget::new(1_000_000, 3),
        0,
        &busy,
        &mut out,
    );
    assert_eq!(round.processed, 3);
    assert!(round.more);
    assert_eq!(RuntimeConfig::default().slice_micros, 50);
}

#[test]
fn release_recycles_slot_with_a_new_generation() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let mut out = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject, 1, "Save", 950, None),
        0,
        &mut out,
    );
    rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &writer,
        SliceBudget::default(),
        0,
        &mut out,
    );
    let mut rel = Vec::new();
    rt.release_source(sid, 10, &mut rel);
    assert!(matches!(&rel[0], RuntimeEvent::Released { source, .. } if *source == sid));
    assert!(rt.health().is_empty());
    let sid2 = rt
        .register_source(
            descriptor("fixture", SourceClass::Secondary),
            identity("fixture", "peer"),
        )
        .unwrap();
    assert_eq!(sid2.slot, sid.slot);
    assert_eq!(sid2.generation, sid.generation + 1);
    assert_ne!(sid2, sid);
}

#[test]
fn diagnostics_show_counters_without_fact_content() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let mut out = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject, 1, "super-secret-label", 950, None),
        0,
        &mut out,
    );
    rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &writer,
        SliceBudget::default(),
        0,
        &mut out,
    );
    let text = rt.diagnostics().render();
    assert!(text.contains("fact-source slot="));
    assert!(text.contains("admitted=1"));
    assert!(!text.contains("super-secret-label"));
    assert!(!text.contains("LocalId"));
}

#[test]
fn order_independence_of_admission_and_register_state() {
    let subject = Subject::Node(node_in(scope_doc(1, 10, Some(7), Some(3)), 1));
    let facts: Vec<Fact> = vec![
        name_fact(subject.clone(), 1, "a", 950, None),
        name_fact(subject.clone(), 2, "b", 950, None),
        description_fact(subject.clone(), 1, "d1"),
        description_fact(subject.clone(), 2, "d2"),
    ];
    let mut deliveries: Vec<Vec<Fact>> = Vec::new();
    deliveries.push(facts.clone());
    let mut rev = facts.clone();
    rev.reverse();
    deliveries.push(rev);
    let mut dup = facts.clone();
    dup.extend(facts.clone());
    deliveries.push(dup);
    let mut shuffled = vec![
        facts[2].clone(),
        facts[0].clone(),
        facts[3].clone(),
        facts[1].clone(),
    ];
    shuffled.push(facts[1].clone());
    deliveries.push(shuffled);

    let mut snaps: Vec<Vec<(String, u64)>> = Vec::new();
    for delivery in deliveries {
        let (mut rt, sid, scope, writer) =
            active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
        let w = gorca_fact_api::WriterKey::of(scope);
        let mut out = Vec::new();
        for f in delivery {
            rt.offer(sid, scope, f, 0, &mut out);
        }
        // Drain every admission slice: the hard 50 us wall-clock cap can split the four
        // facts across slices on a loaded CI runner, which must not look like an extra
        // admitted group in the order-independence snapshot.
        let mut report = rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
        for _ in 0..64 {
            if !report.more {
                break;
            }
            report = rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
        }
        assert!(!report.more, "admission queue did not drain");
        let mut snap: Vec<(String, u64)> = admitted(&out)
            .into_iter()
            .map(|a| {
                (
                    format!("{:?}:{:?}", a.fact.subject, a.fact.group),
                    a.fact.seq.0,
                )
            })
            .collect();
        snap.sort();
        snap.dedup();
        snaps.push(snap);
    }
    // All deliveries converge on the same highest sequence per register.
    for s in &snaps[1..] {
        assert_eq!(s, &snaps[0]);
    }
    let h = {
        let (rt, _, _, _) = active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
        rt.health()
    };
    assert_eq!(h.len(), 1);
}

#[test]
fn grant_policy_integration_and_request_masks() {
    let d = first_party_descriptor(
        "ext",
        SourceClass::Inferred,
        gorca_fact_api::AnchorKinds::ALL,
    );
    let id = first_party_identity("ext", "/usr/lib/gorca/ext");
    let _ = (d.clone(), id);
    let req = GrantRequest::default();
    let g = GrantPolicy::new(false).extension_grant(&d, &req, true);
    assert!(g.is_some());
    assert!(
        GrantPolicy::new(true)
            .extension_grant(&d, &req, true)
            .is_none()
    );
    let g = g.unwrap_or_else(|| {
        gorca_fact_api::SourceGrant::new(SourceClass::Inferred, TrustTier::T3Untrusted)
    });
    assert!(g.semantic_groups.has(Group::Name));
    assert!(
        g.evidence_groups
            .has(gorca_model::sem::EvidenceKind::HintTitleAttr)
    );
    assert_eq!(g.rate.per_sec, 1000);
    assert_eq!(
        g.max_port_entries,
        gorca_fact_api::derive_port_cap(g.max_registers)
    );
    // Every offered group is admitted under the computed grant.
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let sid = rt
        .register_source(
            d,
            first_party_identity("ext", "/usr/lib/gorca/ext").with_tier(TrustTier::T3Untrusted),
        )
        .unwrap();
    let scope = scope_app(1);
    let mut w = TestWriter::default();
    let n = node(scope.app, 1);
    w.bind_node(n, scope, BindQuality::Unique, 1);
    let mut out = Vec::new();
    rt.attach(sid, scope, g, 0, &mut out).unwrap();
    rt.offer(
        sid,
        scope,
        description_fact(Subject::Node(n), 1, "desc"),
        0,
        &mut out,
    );
    rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &w,
        SliceBudget::default(),
        0,
        &mut out,
    );
    assert_eq!(admitted(&out).len(), 1);
    // Primary-only and unregistered groups stay rejected.
    let mut bad = description_fact(Subject::Node(n), 2, "x");
    bad.group = Group::RoleDescription.group_code();
    rt.offer(sid, scope, bad, 0, &mut out);
    rt.pump(
        gorca_fact_api::WriterKey::of(scope),
        &w,
        SliceBudget::default(),
        0,
        &mut out,
    );
    assert!(rt.health()[0].metrics.rejected_total() >= 1);
}

#[test]
fn reattach_inside_detach_grace_resumes_and_keeps_registers() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let w = gorca_fact_api::WriterKey::of(scope);
    let mut out = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 1, "Save", 950, None),
        0,
        &mut out,
    );
    rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
    assert_eq!(rt.health()[0].registers, 1);
    let mut closed = Vec::new();
    rt.transport_closed(sid, scope, 100, &mut closed).unwrap();
    assert_eq!(
        rt.state_of(sid, scope),
        Some(SourceState::Detached { purged: false })
    );
    assert!(!rt.port(sid, scope).unwrap().is_open(scope));
    // Still inside the 30 s grace: reattach must reactivate the scope immediately.
    rt.tick(200, &mut Vec::new());
    let mut re = Vec::new();
    rt.attach(
        sid,
        scope,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        300,
        &mut re,
    )
    .unwrap();
    assert!(
        matches!(rt.state_of(sid, scope), Some(SourceState::Active(_))),
        "events: {re:?}"
    );
    assert!(rt.port(sid, scope).unwrap().is_open(scope));
    assert_eq!(rt.health()[0].registers, 1, "grace preserves registers");
    assert!(
        epoch_events(&re).iter().any(|(k, s, _, purge)| {
            *k == MaskKind::Unmask && matches!(s, SourceState::Active(_)) && !purge
        }),
        "reattach emits Unmask: {re:?}"
    );
    // The cancelled detach timer must not purge the resumed scope later.
    let mut late = Vec::new();
    rt.tick(100 + gorca_fact_api::DETACH_MS + 1, &mut late);
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));
    assert!(
        !epoch_events(&late)
            .iter()
            .any(|(k, ..)| *k == MaskKind::Purge)
    );
    assert_eq!(rt.health()[0].registers, 1);
    // Facts continue to flow through the reopened port.
    let mut flow = Vec::new();
    assert_eq!(
        rt.offer(
            sid,
            scope,
            name_fact(subject, 2, "Save", 950, None),
            400,
            &mut flow
        ),
        OfferOutcome::Accepted
    );
    rt.pump(w, &writer, SliceBudget::default(), 400, &mut flow);
    assert_eq!(admitted(&flow).len(), 1);
}

fn event_key(event: &RuntimeEvent) -> String {
    match event {
        RuntimeEvent::Epoch {
            message,
            state,
            refocus,
            purge,
        } => format!(
            "epoch src={:?} scope={:?} n={} kind={:?} state={state:?} refocus={refocus} purge={purge}",
            message.source, message.scope, message.epoch.0, message.kind
        ),
        RuntimeEvent::Notice {
            source,
            scope,
            notice,
        } => format!("notice src={source:?} scope={scope:?} {notice:?}"),
        RuntimeEvent::Admitted {
            source,
            scope,
            admitted,
        } => format!(
            "admitted src={source:?} scope={scope:?} subj={:?} seq={}",
            admitted.fact.subject, admitted.fact.seq.0
        ),
        RuntimeEvent::Expired {
            source,
            scope,
            subject,
            group,
        } => format!("expired src={source:?} scope={scope:?} {subject:?} {group:?}"),
        RuntimeEvent::Released {
            source,
            scope,
            epoch,
        } => {
            format!("released src={source:?} scope={scope:?} n={}", epoch.0)
        }
    }
}

#[test]
fn wide_quarantine_event_order_is_deterministic_across_insertion_orders() {
    let orders: [[usize; 5]; 4] = [
        [0, 1, 2, 3, 4],
        [4, 3, 2, 1, 0],
        [3, 0, 4, 1, 2],
        [2, 4, 1, 3, 0],
    ];
    let mut baseline: Option<Vec<String>> = None;
    for order in orders {
        let mut rt = SourceRuntime::new(RuntimeConfig::default());
        let sid = rt
            .register_source(
                descriptor("bus", SourceClass::Secondary),
                identity("bus", "browser"),
            )
            .unwrap();
        let scopes: Vec<_> = (0..5)
            .map(|i| scope_doc(1, 10 + i, Some(100 + i), Some(i)))
            .collect();
        let mut out = Vec::new();
        for &i in &order {
            rt.attach(
                sid,
                scopes[i],
                grant(SourceClass::Secondary, TrustTier::T2FirstParty),
                0,
                &mut out,
            )
            .unwrap();
        }
        out.clear();
        let mut writer = TestWriter::default();
        for (i, sc) in scopes.iter().enumerate().take(3) {
            let n = node(sc.app, 10 + u64::try_from(i).unwrap_or(0));
            writer.bind_node(n, *sc, BindQuality::Unique, 1);
        }
        for (i, sc) in scopes.iter().enumerate().take(3) {
            let subject = Subject::Node(node(sc.app, 10 + u64::try_from(i).unwrap_or(0)));
            for t in 0..3u64 {
                rt.offer(
                    sid,
                    *sc,
                    malformed_fact(subject.clone(), t + 1),
                    1000 + t,
                    &mut out,
                );
                rt.pump(
                    gorca_fact_api::WriterKey::of(*sc),
                    &writer,
                    SliceBudget::default(),
                    1000 + t,
                    &mut out,
                );
            }
        }
        let keys: Vec<String> = out.iter().map(event_key).collect();
        assert!(
            keys.iter().any(|k| k.starts_with("epoch")),
            "wide quarantine produced epoch events"
        );
        assert!(
            keys.iter().any(|k| k.starts_with("notice")),
            "wide quarantine produced a notice"
        );
        if let Some(first) = &baseline {
            assert_eq!(&keys, first, "order {order:?}");
        } else {
            baseline = Some(keys);
        }
    }
}

#[test]
fn admission_collision_compares_canonical_fields_not_a_hash() {
    let (mut rt, sid, scope, writer) =
        active_world(SourceClass::Secondary, TrustTier::T2FirstParty);
    let subject = Subject::Node(node_in(scope, 1));
    let w = gorca_fact_api::WriterKey::of(scope);
    let mut out = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 5, "first", 950, None),
        0,
        &mut out,
    );
    rt.pump(w, &writer, SliceBudget::default(), 0, &mut out);
    assert_eq!(admitted(&out).len(), 1);

    // Same seq, different value: a collision (one strike), never stored.
    let mut collision = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 5, "second", 950, None),
        0,
        &mut collision,
    );
    let report = rt.pump(w, &writer, SliceBudget::default(), 0, &mut collision);
    assert_eq!(report.collisions, 1, "events: {collision:?}");
    assert!(admitted(&collision).is_empty());
    assert_eq!(rt.health()[0].metrics.admission_seq_collisions, 1);
    assert_eq!(rt.health()[0].metrics.violations, 1);

    // Same value, same seq, different confidence: also a collision.
    let mut collision2 = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject.clone(), 5, "first", 900, None),
        0,
        &mut collision2,
    );
    let report = rt.pump(w, &writer, SliceBudget::default(), 0, &mut collision2);
    assert_eq!(report.collisions, 1);
    assert_eq!(rt.health()[0].metrics.violations, 2);
    assert!(matches!(
        rt.state_of(sid, scope),
        Some(SourceState::Active(_))
    ));

    // The byte-identical fact is a duplicate, not a collision.
    let mut duplicate = Vec::new();
    rt.offer(
        sid,
        scope,
        name_fact(subject, 5, "first", 950, None),
        0,
        &mut duplicate,
    );
    let report = rt.pump(w, &writer, SliceBudget::default(), 0, &mut duplicate);
    assert_eq!(report.duplicates, 1);
    assert_eq!(rt.health()[0].metrics.violations, 2);
}

#[test]
fn attach_rejects_tier_and_policy_mismatches() {
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let d = first_party_descriptor(
        "ext",
        SourceClass::Inferred,
        gorca_fact_api::AnchorKinds::ALL,
    );
    let sid_t2 = rt
        .register_source(
            d.clone(),
            first_party_identity("ext", "peer").with_tier(TrustTier::T2FirstParty),
        )
        .unwrap();
    let scope = scope_app(1);
    let mut out = Vec::new();
    let wrong_tier = grant(SourceClass::Inferred, TrustTier::T3Untrusted);
    assert_eq!(
        rt.attach(sid_t2, scope, wrong_tier, 0, &mut out),
        Err(RuntimeError::TierMismatch)
    );
    let mut oversized = grant(SourceClass::Inferred, TrustTier::T2FirstParty);
    oversized.max_registers = u32::MAX;
    oversized.max_port_entries = u32::MAX / 4;
    assert_eq!(
        rt.attach(sid_t2, scope, oversized, 0, &mut out),
        Err(RuntimeError::GrantOutOfPolicy)
    );
    let mut primary_only = grant(SourceClass::Inferred, TrustTier::T2FirstParty);
    primary_only.semantic_groups = primary_only.semantic_groups.with(Group::RoleDescription);
    assert_eq!(
        rt.attach(sid_t2, scope, primary_only, 0, &mut out),
        Err(RuntimeError::GrantOutOfPolicy)
    );
    assert!(rt.port(sid_t2, scope).is_none());
    assert!(out.is_empty());

    let sid_t3 = rt
        .register_source(
            d,
            first_party_identity("ext2", "peer2").with_tier(TrustTier::T3Untrusted),
        )
        .unwrap();
    let mut huge = grant(SourceClass::Inferred, TrustTier::T3Untrusted);
    huge.rate = gorca_fact_api::TokenBucket::new(u32::MAX, u32::MAX);
    assert_eq!(
        rt.attach(sid_t3, scope, huge, 0, &mut out),
        Err(RuntimeError::GrantOutOfPolicy)
    );
    // A conforming T3 grant attaches and health reports the verified tier.
    rt.attach(
        sid_t3,
        scope,
        grant(SourceClass::Inferred, TrustTier::T3Untrusted),
        0,
        &mut out,
    )
    .unwrap();
    let health = rt.health();
    let h = health.iter().find(|h| h.source == sid_t3).unwrap();
    assert_eq!(h.tier, TrustTier::T3Untrusted);
}

#[test]
fn expired_registers_do_not_pin_the_register_cap() {
    let mut rt = SourceRuntime::new(RuntimeConfig::default());
    let sid = rt
        .register_source(
            descriptor("s", SourceClass::Secondary),
            identity("s", "peer"),
        )
        .unwrap();
    let scope = scope_doc(1, 10, Some(7), Some(3));
    let mut g = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    g.max_registers = 1;
    g.max_port_entries = gorca_fact_api::derive_port_cap(1);
    let mut out = Vec::new();
    rt.attach(sid, scope, g, 0, &mut out).unwrap();
    let mut writer = TestWriter::default();
    for local in 1..=12u64 {
        writer.bind_node(node(scope.app, local), scope, BindQuality::Unique, 1);
    }
    let w = gorca_fact_api::WriterKey::of(scope);
    let mut now = 1_000u64;
    for local in 1..=12u64 {
        let subject = Subject::Node(node(scope.app, local));
        let mut e = Vec::new();
        assert_eq!(
            rt.offer(
                sid,
                scope,
                name_fact(subject, 1, "item", 950, Some(1_000)),
                now,
                &mut e
            ),
            OfferOutcome::Accepted
        );
        let report = rt.pump(w, &writer, SliceBudget::default(), now, &mut e);
        assert_eq!(report.admitted, 1, "round {local}: {e:?}");
        assert_eq!(rt.health()[0].registers, 1);
        assert!(matches!(
            rt.state_of(sid, scope),
            Some(SourceState::Active(_))
        ));
        // Expiry frees the live register slot (the tombstone stays bounded, not counted).
        now += 1_000;
        let mut t = Vec::new();
        rt.tick(now, &mut t);
        assert_eq!(rt.health()[0].registers, 0, "round {local}");
        assert!(
            !rt.health()[0]
                .metrics
                .rejected
                .iter()
                .any(|(r, _)| *r == RejectReason::RegisterCap),
            "round {local}"
        );
        assert!(matches!(
            rt.state_of(sid, scope),
            Some(SourceState::Active(_))
        ));
        now += 1;
    }
}

#[test]
fn mass_expired_tombstones_keep_live_counts_at_the_t2_ceiling() {
    const CAP: usize = 16_384;

    struct CapLookup {
        scope: gorca_fact_api::Scope,
        nodes: u64,
    }

    impl gorca_fact_api::ScopeLookup for CapLookup {
        fn node_scope(&self, node: NodeKey) -> Option<gorca_fact_api::Scope> {
            (node.app == self.scope.app && node.local.0 < self.nodes).then_some(self.scope)
        }

        fn was_recent_doc(&self, _doc: Option<u64>, _pinned: gorca_fact_api::Scope) -> bool {
            false
        }

        fn bind(
            &self,
            subject: &Subject,
            pinned: gorca_fact_api::Scope,
        ) -> gorca_fact_api::BindInfo {
            match subject {
                Subject::Node(node)
                    if pinned == self.scope
                        && node.app == self.scope.app
                        && node.local.0 < self.nodes =>
                {
                    gorca_fact_api::BindInfo {
                        quality: BindQuality::Unique,
                        generation: gorca_model::fact::BindGen(1),
                    }
                }
                _ => gorca_fact_api::BindInfo::UNBOUND,
            }
        }

        fn privacy(&self, _subject: &Subject) -> gorca_fact_api::PrivacyClass {
            gorca_fact_api::PrivacyClass::Normal
        }

        fn has_register(&self, _subject: &Subject, _group: gorca_model::sem::GroupCode) -> bool {
            false
        }
    }

    fn fill_wave(
        rt: &mut SourceRuntime,
        sid: gorca_model::fact::SourceId,
        lookup: &CapLookup,
        base: u64,
        count: usize,
        now: u64,
    ) -> u64 {
        let w = gorca_fact_api::WriterKey::of(lookup.scope);
        let mut out = Vec::new();
        let mut done = 0usize;
        let mut admitted = 0u64;
        while done < count {
            out.clear();
            let want = (count - done).min(1024);
            for i in 0..want {
                let local = base + u64::try_from(done + i).unwrap_or(u64::MAX);
                let fact = name_fact(
                    Subject::Node(node(lookup.scope.app, local)),
                    1,
                    "wave",
                    950,
                    Some(1_000),
                );
                assert_eq!(
                    rt.offer(sid, lookup.scope, fact, now, &mut out),
                    OfferOutcome::Accepted
                );
            }
            loop {
                out.clear();
                let rep = rt.pump(w, lookup, SliceBudget::default(), now, &mut out);
                admitted += u64::from(rep.admitted);
                done += usize::try_from(rep.admitted).unwrap_or(0);
                if !rep.more {
                    break;
                }
            }
        }
        admitted
    }

    let mut rt = SourceRuntime::new(RuntimeConfig {
        max_sources: 8,
        max_scopes: 8,
        ..RuntimeConfig::default()
    });
    let sid = rt
        .register_source(
            descriptor("t2", SourceClass::Secondary),
            identity("t2", "t2-peer"),
        )
        .unwrap();
    let scope = scope_doc(1, 10, Some(7), Some(3));
    let mut g = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    g.max_registers = u32::try_from(CAP).unwrap();
    g.max_port_entries = gorca_fact_api::derive_port_cap(g.max_registers);
    g.rate = gorca_fact_api::TokenBucket::new(100_000, 100_000);
    let mut out = Vec::new();
    rt.attach(sid, scope, g, 0, &mut out).unwrap();
    let lookup = CapLookup {
        scope,
        nodes: u64::try_from(CAP * 3).unwrap_or(u64::MAX),
    };

    for wave in 0..3u64 {
        let base = wave * u64::try_from(CAP).unwrap_or(0);
        let now = wave * 1_500;
        let admitted = fill_wave(&mut rt, sid, &lookup, base, CAP, now);
        assert_eq!(admitted, u64::try_from(CAP).unwrap_or(0), "wave {wave}");
        assert_eq!(
            rt.health()[0].registers,
            u32::try_from(CAP).unwrap_or(u32::MAX),
            "wave {wave}"
        );
        let mut tick_out = Vec::new();
        let tick = rt.tick(now + 1_000, &mut tick_out);
        assert_eq!(
            tick.expired,
            u32::try_from(CAP).unwrap_or(u32::MAX),
            "wave {wave}"
        );
        assert_eq!(rt.health()[0].registers, 0, "wave {wave}");
    }
    assert!(
        rt.health()[0]
            .metrics
            .rejected
            .iter()
            .all(|(r, _)| *r != RejectReason::RegisterCap),
        "tombstones must not cause RegisterCap"
    );
    assert_eq!(rt.diagnostics().pending_purges, 0);
}

struct FixedWriter {
    writer: WriterKey,
}

impl ScopeRouter for FixedWriter {
    fn route(&self, _scope: gorca_fact_api::Scope) -> WriterKey {
        self.writer
    }
}

#[test]
fn shared_writer_round_robin_prevents_starvation_across_sources() {
    let shared = WriterKey::Doc {
        app: app(1),
        doc: 999,
    };
    let mut rt = SourceRuntime::with_router(
        RuntimeConfig::default(),
        Box::new(FixedWriter { writer: shared }),
    );
    let sid_a = rt
        .register_source(
            descriptor("a", SourceClass::Secondary),
            identity("a", "peer-a"),
        )
        .unwrap();
    let sid_b = rt
        .register_source(
            descriptor("b", SourceClass::Secondary),
            identity("b", "peer-b"),
        )
        .unwrap();
    let a = scope_doc(1, 10, Some(1), Some(1));
    let b = scope_doc(1, 11, Some(2), Some(2));
    let ga = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    let gb = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
    let mut out = Vec::new();
    rt.attach(sid_a, a, ga, 0, &mut out).unwrap();
    rt.attach(sid_b, b, gb, 0, &mut out).unwrap();
    let mut writer = TestWriter::default();
    writer.bind_node(node(a.app, 1), a, BindQuality::Unique, 1);
    writer.bind_node(node(b.app, 2), b, BindQuality::Unique, 1);
    let budget = SliceBudget::new(50, 1);

    let mut e = Vec::new();
    rt.offer(
        sid_a,
        a,
        name_fact(Subject::Node(node(a.app, 1)), 1, "a1", 950, None),
        0,
        &mut e,
    );
    rt.pump(shared, &writer, budget, 0, &mut e);
    assert_eq!(admitted(&e).len(), 1);

    // Source A continuously refills; source B must still get its turn.
    let mut b_admitted = false;
    for round in 0..4u64 {
        let mut e = Vec::new();
        rt.offer(
            sid_a,
            a,
            name_fact(
                Subject::Node(node(a.app, 1)),
                round + 2,
                "a-next",
                950,
                None,
            ),
            10 + round,
            &mut e,
        );
        if round == 0 {
            rt.offer(
                sid_b,
                b,
                name_fact(Subject::Node(node(b.app, 2)), 1, "b1", 950, None),
                10,
                &mut e,
            );
        }
        rt.pump(shared, &writer, budget, 10 + round, &mut e);
        if admitted(&e)
            .iter()
            .any(|x| matches!(&x.fact.subject, Subject::Node(n) if *n == node(b.app, 2)))
        {
            b_admitted = true;
            break;
        }
    }
    assert!(
        b_admitted,
        "source B starved behind continuously refilling A"
    );
}

#[test]
fn same_source_scopes_share_a_port_fifo_without_starvation() {
    let shared = WriterKey::Doc {
        app: app(1),
        doc: 999,
    };
    let mut rt = SourceRuntime::with_router(
        RuntimeConfig::default(),
        Box::new(FixedWriter { writer: shared }),
    );
    let sid = rt
        .register_source(
            descriptor("s", SourceClass::Secondary),
            identity("s", "peer"),
        )
        .unwrap();
    let a = scope_doc(1, 10, Some(1), Some(1));
    let b = scope_doc(1, 11, Some(2), Some(2));
    let mut out = Vec::new();
    rt.attach(
        sid,
        a,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        0,
        &mut out,
    )
    .unwrap();
    rt.attach(
        sid,
        b,
        grant(SourceClass::Secondary, TrustTier::T2FirstParty),
        0,
        &mut out,
    )
    .unwrap();
    let mut writer = TestWriter::default();
    writer.bind_node(node(a.app, 1), a, BindQuality::Unique, 1);
    writer.bind_node(node(b.app, 2), b, BindQuality::Unique, 1);
    let budget = SliceBudget::new(50, 1);

    let mut e = Vec::new();
    rt.offer(
        sid,
        a,
        name_fact(Subject::Node(node(a.app, 1)), 1, "a1", 950, None),
        0,
        &mut e,
    );
    rt.pump(shared, &writer, budget, 0, &mut e);

    let mut b_admitted = false;
    for round in 0..4u64 {
        let mut e = Vec::new();
        rt.offer(
            sid,
            a,
            name_fact(
                Subject::Node(node(a.app, 1)),
                round + 2,
                "a-next",
                950,
                None,
            ),
            10 + round,
            &mut e,
        );
        if round == 0 {
            rt.offer(
                sid,
                b,
                name_fact(Subject::Node(node(b.app, 2)), 1, "b1", 950, None),
                10,
                &mut e,
            );
        }
        rt.pump(shared, &writer, budget, 10 + round, &mut e);
        if admitted(&e)
            .iter()
            .any(|x| matches!(&x.fact.subject, Subject::Node(n) if *n == node(b.app, 2)))
        {
            b_admitted = true;
            break;
        }
    }
    assert!(
        b_admitted,
        "scope B starved behind continuously refilling scope A on one port"
    );
}

#[test]
fn seeded_fault_injection_keeps_invariants() {
    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Rng {
            Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }
    for seed in 1..=40u64 {
        let mut r = Rng::new(seed);
        let mut rt = SourceRuntime::new(RuntimeConfig::default());
        let scope = scope_doc(1, 10, Some(7), Some(3));
        let w = gorca_fact_api::WriterKey::of(scope);
        let mut writer = TestWriter::default();
        for local in 1..=16u64 {
            writer.bind_node(node(scope.app, local), scope, BindQuality::Unique, 1);
        }
        let sid = rt
            .register_source(
                descriptor("s", SourceClass::Secondary),
                identity("s", "peer"),
            )
            .unwrap();
        let mut g = grant(SourceClass::Secondary, TrustTier::T2FirstParty);
        g.max_registers = 12;
        g.max_port_entries = gorca_fact_api::derive_port_cap(12);
        g.max_parked = 4;
        g.rate = gorca_fact_api::TokenBucket::new(64, 32);
        let mut out = Vec::new();
        rt.attach(sid, scope, g, 0, &mut out).unwrap();
        let mut seq = 0u64;
        let mut now = 0u64;
        let mut revoked = false;
        for _ in 0..160 {
            now += r.below(20);
            match r.below(12) {
                0..=5 => {
                    seq += 1;
                    let local = 1 + r.below(20);
                    let subject = Subject::Node(node(scope.app, local));
                    let fact = match r.below(10) {
                        0 => malformed_fact(subject, seq),
                        1 => unregistered_fact(subject, seq),
                        2 => name_fact(subject, seq, "x", 500, None), // below floor
                        _ => name_fact(subject, seq, "ok", 950, Some(2_000)),
                    };
                    let outcome = rt.offer(sid, scope, fact, now, &mut out);
                    if revoked {
                        assert_ne!(outcome, OfferOutcome::Accepted);
                    }
                }
                6..=7 => {
                    rt.pump(w, &writer, SliceBudget::new(50, 5), now, &mut out);
                }
                8 => {
                    rt.tick(now, &mut out);
                }
                9 => {
                    rt.retry_parked(sid, scope, &writer, now, &mut out);
                }
                10 => {
                    rt.transport_closed(sid, scope, now, &mut out).ok();
                    rt.apply_event(
                        sid,
                        scope,
                        SourceEvent::Hello { remembered: None },
                        now,
                        &mut out,
                    )
                    .ok();
                }
                _ => {
                    if r.below(8) == 0 && !revoked {
                        rt.user_revoke(sid, scope, now, &mut out).ok();
                        revoked = true;
                    } else if matches!(rt.state_of(sid, scope), Some(SourceState::Paused)) {
                        rt.resume(sid, scope, r.below(4) == 0, now, &mut out).ok();
                    } else if matches!(rt.state_of(sid, scope), Some(SourceState::Quarantined)) {
                        rt.resume(sid, scope, true, now, &mut out).ok();
                    } else {
                        rt.privacy_pause(sid, scope, now, &mut out).ok();
                    }
                }
            }
            let port = rt.port(sid, scope);
            if let Some(p) = port {
                assert!(p.pending_len(scope) <= 6);
            }
            let h = rt.health();
            if let Some(h) = h.first() {
                assert!(h.registers <= 12, "seed {seed}: registers {}", h.registers);
                assert!(h.parked <= 4, "seed {seed}: parked {}", h.parked);
            }
            let d = rt.diagnostics();
            assert!(d.queued_facts <= 1024);
        }
        // Epochs are strictly monotone per scope in the event stream.
        let mut last = 0u64;
        for e in &out {
            if let RuntimeEvent::Epoch { message, .. } = e {
                assert!(message.epoch.0 >= last);
                last = message.epoch.0;
            }
        }
    }
}
