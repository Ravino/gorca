// SPDX-License-Identifier: GPL-3.0-or-later
//! Worker, cache, deadline, storm and privacy tests (ADR-0036 §5.2–5.3).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::wildcard_enum_match_arm,
    clippy::match_wildcard_for_single_variants,
    clippy::trivially_copy_pass_by_ref,
    clippy::needless_pass_by_value
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gorca_config::ExperimentalSettings;
use gorca_graph::types::EdgeKind;
use gorca_graph::{GraphKeys, GraphScope, GraphSnapshot, NodeFeatures, pack_flags};
use gorca_model::{AppId, ConnectorId, DocId, DocNodeId, Epoch, LocalId, NodeKey, SemRole};
use gorca_represent::tables::FieldParams;
use gorca_represent::units::{Availability, Context, Milli};
use gorca_represent::{CoverageStatus, to_jsonl};
use gorca_rt::CancellationToken;
use gorca_rt::mpsc;

use super::worker::{build_from_source, run_single_job};
use super::*;
use crate::reader::BackgroundMsg;
use crate::review::cursor::ReviewNode;

fn avail() -> Availability {
    [Milli::ONE, Milli::ZERO, Milli::ZERO]
}

fn ctx() -> Context {
    DEFAULT_CONTEXT
}

fn flags_known() -> u16 {
    pack_flags(0, true, 0)
}

fn node(
    role: SemRole,
    name_len: u16,
    desc_len: u16,
    text_len: u32,
    redacted: bool,
) -> NodeFeatures {
    NodeFeatures {
        role: role as u16,
        flags: flags_known(),
        redacted,
        name_len,
        desc_len,
        text_len,
        ..NodeFeatures::default()
    }
}

fn snapshot_with(
    scope: GraphScope,
    revision: u64,
    nodes: Vec<NodeFeatures>,
    edges: &[(u32, u32, EdgeKind)],
) -> GraphSnapshot {
    let mut sorted: Vec<(u32, u32, EdgeKind)> = edges.to_vec();
    sorted.sort_by_key(|(from, to, kind)| (*from, *to, kind.ordinal()));
    let n = nodes.len();
    let mut offsets: Vec<u32> = Vec::with_capacity(n + 1);
    let mut targets = Vec::new();
    let mut kinds = Vec::new();
    let mut cursor = 0usize;
    for i in 0..n {
        offsets.push(targets.len() as u32);
        while cursor < sorted.len() && sorted[cursor].0 as usize == i {
            targets.push(sorted[cursor].1);
            kinds.push(sorted[cursor].2);
            cursor += 1;
        }
    }
    offsets.push(targets.len() as u32);
    GraphSnapshot {
        scope,
        built_at: Instant::now(),
        epoch: Epoch(1),
        revision,
        nodes: nodes.into(),
        edge_offsets: offsets.into(),
        edge_targets: targets.into(),
        edge_kinds: kinds.into(),
        truncated: false,
    }
}

fn doc_scope(doc: u32) -> GraphScope {
    GraphScope::Document(DocId(doc))
}

fn fixture(doc: u32, revision: u64) -> GraphSnapshot {
    snapshot_with(
        doc_scope(doc),
        revision,
        vec![
            node(SemRole::Paragraph, 5, 0, 20, false),
            node(SemRole::Math, 0, 0, 0, false),
            node(SemRole::Img, 0, 0, 0, false),
            node(SemRole::Generic, 3, 0, 0, false),
            node(SemRole::Paragraph, 7, 0, 9, true),
        ],
        &[(1, 0, EdgeKind::Child)],
    )
}

fn refs(doc: u32, snap: &GraphSnapshot) -> Vec<ScopeNodeRef> {
    (0..snap.nodes.len())
        .map(|i| ScopeNodeRef {
            scope: doc_scope(doc),
            node: ReviewNode::Doc {
                doc: DocId(doc),
                node: DocNodeId::from_parts(i as u32, 0),
            },
        })
        .collect()
}

fn source(doc: u32, revision: u64) -> (ScopeSource, GraphSnapshot) {
    let snap = fixture(doc, revision);
    let r = refs(doc, &snap);
    (ScopeSource::Fixture(snap.clone(), r), snap)
}

fn key_for(snap: &GraphSnapshot, rt: &RepresentationRuntime) -> FieldKey {
    FieldKey::new(
        snap.scope,
        snap.revision,
        rt.epoch(),
        &avail(),
        &ctx(),
        rt.params(),
    )
}

fn request(
    rt: &RepresentationRuntime,
    source: ScopeSource,
    availability: &Availability,
) -> ReprRequest {
    let scope = source.scope();
    let revision = source.revision();
    let key = FieldKey::new(
        scope,
        revision,
        rt.epoch(),
        availability,
        &ctx(),
        rt.params(),
    );
    let job = rt.shared.next_job.fetch_add(1, Ordering::Relaxed);
    ReprRequest {
        job,
        key,
        source,
        kind: ReprRequestKind::Field,
        deadline: Instant::now() + rt.deadline(),
    }
}

#[test]
fn off_runtime_has_no_worker_channel_or_cache_and_commands_see_disabled() {
    let rt = RepresentationRuntime::off();
    assert!(!rt.is_enabled());
    assert!(!rt.related_enabled());
    assert!(!rt.summaries_enabled());
    assert!(!rt.has_worker_channel());
    let (src, snap) = source(1, 3);
    assert!(matches!(
        rt.lookup(&src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Disabled
    ));
    assert!(matches!(
        rt.peek(&src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Disabled
    ));
    assert!(matches!(
        rt.lookup_or_request(src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Disabled
    ));
    assert!(matches!(
        rt.cached(&key_for(&snap, &rt)),
        CacheLookup::Disabled
    ));
    assert_eq!(rt.cached_entries(), 0);
    assert_eq!(rt.cached_bytes(), 0);
    // Safe mode with content configured reports only the withheld-content counter; an ordinary
    // flag-off runtime keeps the exact 0.6 counters text.
    assert!(!rt.counters_extra().contains("repr_content_safe_off"));
    rt.note_content_safe_off();
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_content_safe_off = 1"), "{extra}");
    assert!(extra.contains("repr_content_builds = 0"), "{extra}");

    let (off, rx) = RepresentationRuntime::from_experimental(
        &ExperimentalSettings {
            representation: false,
            ..ExperimentalSettings::default()
        },
        GraphKeys::process_keys(),
    );
    assert!(!off.is_enabled());
    assert!(rx.is_none());
    assert!(!off.has_worker_channel());
}

#[test]
fn experimental_flags_respect_dependencies_and_safe_mode() {
    let all_on = ExperimentalSettings {
        representation: true,
        related: true,
        summaries: true,
        map_surface: true,
        semantic_graph: false,
        semantic_alternative: false,
        ..ExperimentalSettings::default()
    };
    let (rt, rx) = RepresentationRuntime::from_experimental(&all_on, GraphKeys::process_keys());
    assert!(rt.is_enabled());
    assert!(rt.related_enabled());
    assert!(rt.summaries_enabled());
    assert!(rx.is_some());
    assert!(rt.has_worker_channel());

    let related_off = ExperimentalSettings {
        representation: true,
        related: false,
        summaries: true,
        map_surface: false,
        semantic_graph: false,
        semantic_alternative: false,
        ..ExperimentalSettings::default()
    };
    let (rt, rx) =
        RepresentationRuntime::from_experimental(&related_off, GraphKeys::process_keys());
    assert!(rt.is_enabled());
    assert!(!rt.related_enabled());
    assert!(!rt.summaries_enabled(), "summaries require related");
    assert!(rx.is_some());

    let safe = all_on.safe_off();
    assert!(!safe.representation && !safe.related && !safe.summaries && !safe.map_surface);
    let (rt, rx) = RepresentationRuntime::from_experimental(&safe, GraphKeys::process_keys());
    assert!(!rt.is_enabled());
    assert!(!rt.related_enabled());
    assert!(!rt.summaries_enabled());
    assert!(rx.is_none());
    rt.note_safe_off();
    assert_eq!(rt.counters().snapshot().safe_off, 1);
}

#[test]
fn fixture_build_is_deterministic_and_status_counts_are_private() {
    let (rt, _rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let req_a = request(&rt, source(1, 7).0, &avail());
    let req_b = request(&rt, source(1, 7).0, &avail());
    let reply_a = run_worker_job_sync(&rt, req_a);
    let reply_b = run_worker_job_sync(&rt, req_b);
    let (field_a, field_b) = match (&reply_a, &reply_b) {
        (ReprReply::Built { field: a, .. }, ReprReply::Built { field: b, .. }) => (a, b),
        other => panic!("expected built fields, got {other:?}"),
    };
    assert_eq!(to_jsonl(&field_a.snapshot), to_jsonl(&field_b.snapshot));
    let report = coverage_alternative_report(&field_a.snapshot, 0);
    assert!(report.is_none());
    assert!(coverage_alternative_report(&field_a.snapshot, 1).is_some());
    let summary = &field_a.snapshot.summary;
    assert!(summary.counts_by_status[CoverageStatus::Covered.code() as usize] >= 1);
    assert!(summary.counts_by_status[CoverageStatus::Redacted.code() as usize] >= 1);
    assert!(summary.counts_by_status[CoverageStatus::ExcludedStructural.code() as usize] >= 1);
    assert!(summary.counts_by_status[CoverageStatus::Uncovered.code() as usize] >= 1);
    // Redacted and structural nodes never enter the chooser lists.
    for cat in gorca_represent::COVERAGE_CATEGORIES {
        for &idx in summary.list(cat) {
            let nf = field_a.snapshot.node(idx).unwrap();
            assert!(!matches!(
                nf.status_enum(),
                Some(CoverageStatus::Redacted | CoverageStatus::ExcludedStructural)
            ));
            assert!(!field_a.identity(idx).unwrap().redacted);
        }
    }
    // A redacted node's identity stays redacted and no raw text appears in the export.
    let redacted_index = field_a
        .snapshot
        .identities
        .iter()
        .position(|id| id.redacted)
        .expect("fixture has a redacted node");
    assert!(redacted_index < field_a.snapshot.nodes.len());
    let jsonl = String::from_utf8(to_jsonl(&field_a.snapshot)).unwrap();
    assert!(jsonl.contains("\"schema\":\"gorca.field.v1\""));
    assert!(!jsonl.contains("Paragraph"));
    assert!(!jsonl.contains("Button"));
}

fn run_worker_job_sync(rt: &RepresentationRuntime, req: ReprRequest) -> ReprReply {
    run_single_job(req, rt)
}

#[test]
fn cache_hit_miss_key_invalidation_and_privacy_epoch() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("enabled runtime has a queue");
    let (src, snap) = source(1, 3);
    let rt_epoch = rt.epoch();
    assert_eq!(rt_epoch, Epoch(1));
    let first = rt.lookup(&src, rt_epoch, &avail(), &ctx());
    assert!(matches!(first, CacheLookup::Missing));
    assert_eq!(rt.counters().snapshot().field_misses, 1);

    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt_epoch, &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let req = rx.try_recv().expect("request queued");
    let key = req.key;
    assert_eq!(key, key_for(&snap, &rt));
    let reply = run_worker_job_sync(&rt, req);
    assert!(matches!(reply, ReprReply::Built { .. }));
    assert!(rt.complete(&reply));
    assert_eq!(rt.counters().snapshot().field_builds, 1);

    let ready = rt.lookup(&src, rt_epoch, &avail(), &ctx());
    let CacheLookup::Ready(field) = ready else {
        panic!("expected ready field");
    };
    assert_eq!(field.key, key);
    assert_eq!(rt.counters().snapshot().field_hits, 1);
    assert_eq!(rt.counters().snapshot().field_nodes, 5);
    assert_eq!(rt.counters().snapshot().field_edges, 1);

    // Availability vector changes the key (speech off flips coverage).
    let speech_off: Availability = [Milli::ZERO, Milli::ONE, Milli::ZERO];
    assert!(matches!(
        rt.lookup(&src, rt_epoch, &speech_off, &ctx()),
        CacheLookup::Missing
    ));
    // A source revision bump keeps serving the last Ready field (stale-while-rebuild) and
    // queues one coalesced refresh for the same scope instead of a cache miss.
    let (src2, _) = source(1, 4);
    let CacheLookup::Ready(stale) = rt.lookup(&src2, rt_epoch, &avail(), &ctx()) else {
        panic!("a live revision bump keeps the ready field");
    };
    assert_eq!(stale.key.revision, 3);
    let refresh = rx.try_recv().expect("stale Ready queues one refresh");
    assert_eq!(refresh.key.scope, doc_scope(1));
    assert_eq!(refresh.key.revision, 4);
    assert!(matches!(
        rt.lookup_or_request(src2.clone(), rt_epoch, &avail(), &ctx()),
        CacheLookup::Ready(_)
    ));
    assert!(
        rx.try_recv().is_err(),
        "pending refresh coalesces revisions"
    );
    // Privacy epoch bump clears the cache (including pending refreshes) and old keys.
    let new_epoch = rt.bump_epoch();
    assert_eq!(new_epoch, Epoch(2));
    assert_eq!(rt.cached_entries(), 0);
    assert_eq!(rt.cached_bytes(), 0);
    assert!(matches!(
        rt.lookup(&src, rt_epoch, &avail(), &ctx()),
        CacheLookup::Missing
    ));
    assert!(matches!(rt.cached(&key), CacheLookup::Missing));
    drop(rx);
}

#[test]
fn lookup_or_request_serves_ready_stale_while_rebuilding_and_drops_incompatible_replies() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("queue");
    let (src1, _) = source(1, 1);
    let first = rt.lookup_or_request(src1.clone(), rt.epoch(), &avail(), &ctx());
    assert!(matches!(first, CacheLookup::Pending));
    let req1 = rx.try_recv().expect("request 1 queued");
    assert_eq!(req1.key.scope, doc_scope(1));
    assert_eq!(rt.counters().snapshot().field_builds, 1);
    assert!(matches!(
        rt.lookup(&src1, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    assert!(matches!(
        rt.lookup_or_request(src1.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    assert!(
        rx.try_recv().is_err(),
        "a pending scope does not enqueue twice"
    );

    // A newer revision while the cold build is in flight coalesces onto it: the worker snapshot
    // captures the live revision and the reply is accepted rather than stale-dropped.
    let (src2, _) = source(1, 2);
    assert!(matches!(
        rt.lookup_or_request(src2.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    assert!(
        rx.try_recv().is_err(),
        "revision-only updates coalesce onto the cold build"
    );
    let reply1 = run_worker_job_sync(&rt, req1);
    assert!(rt.complete(&reply1));
    assert_eq!(rt.counters().snapshot().field_stale_drops, 0);
    let CacheLookup::Ready(field1) = rt.lookup(&src2, rt.epoch(), &avail(), &ctx()) else {
        panic!("ready field serves a newer source revision");
    };
    assert_eq!(field1.key.revision, 1);
    let refresh = rx.try_recv().expect("stale Ready queues a refresh");
    let refresh_job = refresh.job;
    assert_eq!(refresh.key.revision, 2);
    assert!(matches!(
        rt.lookup(&src2, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Ready(_)
    ));
    assert!(rx.try_recv().is_err(), "only one refresh in flight");

    let reply2 = run_worker_job_sync(&rt, refresh);
    assert!(rt.complete(&reply2));
    let CacheLookup::Ready(field2) = rt.lookup(&src2, rt.epoch(), &avail(), &ctx()) else {
        panic!("refreshed field ready");
    };
    assert_eq!(field2.key.revision, 2);
    assert_eq!(rt.counters().snapshot().field_stale_drops, 0);

    // A genuinely incompatible input (availability changes the vector) supersedes the entry;
    // the superseded job now is stale and is dropped.
    let speech_off: Availability = [Milli::ZERO, Milli::ONE, Milli::ZERO];
    assert!(matches!(
        rt.lookup_or_request(src2.clone(), rt.epoch(), &speech_off, &ctx()),
        CacheLookup::Pending
    ));
    let req3 = rx
        .try_recv()
        .expect("incompatible availability queues a new job");
    assert_ne!(req3.job, refresh_job);
    assert!(!rt.complete(&reply2), "superseded job is stale");
    assert_eq!(rt.counters().snapshot().field_stale_drops, 1);
    assert!(matches!(
        rt.lookup(&src2, rt.epoch(), &speech_off, &ctx()),
        CacheLookup::Pending
    ));
    let reply3 = run_worker_job_sync(&rt, req3);
    assert!(rt.complete(&reply3));
    assert!(matches!(
        rt.lookup(&src2, rt.epoch(), &speech_off, &ctx()),
        CacheLookup::Ready(_)
    ));
}

#[test]
fn failed_build_is_cached_and_retried_on_next_request() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("queue");
    // Mismatched target count fails closed.
    let snap = fixture(1, 1);
    let bad = ScopeSource::Fixture(snap, Vec::new());
    assert!(matches!(
        rt.lookup_or_request(bad.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let req = rx.try_recv().expect("request");
    let reply = run_worker_job_sync(&rt, req);
    match &reply {
        ReprReply::Failed { err, .. } => assert_eq!(*err, ReprError::Internal),
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(rt.complete(&reply));
    assert_eq!(rt.counters().snapshot().field_failures, 1);
    assert!(matches!(
        rt.lookup(&bad, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Failed(ReprError::Internal)
    ));
    // An explicit request retries the failed entry.
    assert!(matches!(
        rt.lookup_or_request(bad, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    assert!(rx.try_recv().is_ok());
}

#[test]
fn built_field_stamps_snapshot_revision_when_live_source_advanced() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let (src, snap) = source(1, 7);
    let mut key = key_for(&snap, &rt);
    key.revision = 6;
    let req = ReprRequest {
        job: 1,
        key,
        source: src,
        kind: ReprRequestKind::Field,
        deadline: Instant::now() + FIELD_DEADLINE,
    };
    match run_worker_job_sync(&rt, req) {
        ReprReply::Built { key, field, .. } => {
            assert_eq!(key.revision, 6, "reply carries the request key");
            assert_eq!(
                field.key.revision, 7,
                "field key uses the snapshot revision"
            );
            assert_eq!(field.rev, 7);
            assert_eq!(field.snapshot.meta().revision, 7);
        }
        other => panic!("expected built field, got {other:?}"),
    }
}

#[test]
fn failed_stale_refresh_keeps_ready_and_privacy_revoke_clears_everything() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("queue");
    let (src1, _) = source(1, 1);
    assert!(matches!(
        rt.lookup_or_request(src1, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let req1 = rx.try_recv().expect("cold request");
    let reply1 = run_worker_job_sync(&rt, req1);
    assert!(rt.complete(&reply1));

    let (src2, _) = source(1, 2);
    let CacheLookup::Ready(field) = rt.lookup(&src2, rt.epoch(), &avail(), &ctx()) else {
        panic!("ready field keeps serving");
    };
    assert_eq!(field.key.revision, 1);
    let refresh = rx.try_recv().expect("refresh request");
    let fail = ReprReply::Failed {
        job: refresh.job,
        key: refresh.key,
        err: ReprError::Internal,
    };
    assert!(
        !rt.complete(&fail),
        "refresh failure does not replace Ready"
    );
    assert_eq!(rt.counters().snapshot().field_failures, 1);
    assert_eq!(rt.counters().snapshot().field_stale_drops, 0);
    let CacheLookup::Ready(kept) = rt.lookup(&src2, rt.epoch(), &avail(), &ctx()) else {
        panic!("last Ready field remains after a failed refresh");
    };
    assert_eq!(kept.key.revision, 1);
    let retry = rx.try_recv().expect("next lookup retries refresh");
    assert_ne!(retry.job, refresh.job);

    // Privacy revocation clears the Ready field and the pending refresh immediately.
    let old_key = kept.key;
    let _ = rt.bump_epoch();
    assert_eq!(rt.cached_entries(), 0);
    assert_eq!(rt.cached_bytes(), 0);
    assert!(matches!(rt.cached(&old_key), CacheLookup::Missing));
    assert!(matches!(
        rt.lookup(&src2, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Missing
    ));
    let stale = run_worker_job_sync(&rt, retry);
    assert!(!rt.complete(&stale), "revoked reply is dropped");
    assert_eq!(rt.counters().snapshot().field_stale_drops, 1);
}

#[test]
fn pending_refresh_expiry_does_not_make_ready_field_unavailable() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("queue");
    let (src1, _) = source(1, 1);
    assert!(matches!(
        rt.lookup_or_request(src1, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let req1 = rx.try_recv().expect("cold request");
    let reply1 = run_worker_job_sync(&rt, req1);
    assert!(rt.complete(&reply1));
    let (src2, _) = source(1, 2);
    assert!(matches!(
        rt.lookup(&src2, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Ready(_)
    ));
    assert!(rx.try_recv().is_ok(), "refresh queued");
    rt.force_deadlines_past();
    let expired = rt.expire_deadlines(Instant::now());
    assert_eq!(
        expired.fatal, 0,
        "expired background refresh is not a fatal deadline"
    );
    assert_eq!(
        expired.pending, 1,
        "the expired background refresh is reported separately"
    );
    assert!(matches!(
        rt.lookup(&src2, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Ready(_)
    ));
}

#[test]
fn terminal_redacted_structure_still_builds_a_coverage_field() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let snap = snapshot_with(
        doc_scope(1),
        1,
        vec![
            node(SemRole::Window, 4, 0, 0, false),
            node(SemRole::Terminal, 8, 0, 20, true),
            node(SemRole::Paragraph, 0, 0, 12, true),
        ],
        &[(0, 1, EdgeKind::Child), (1, 2, EdgeKind::Child)],
    );
    let refs = refs(1, &snap);
    let src = ScopeSource::Fixture(snap, refs);
    let key = FieldKey::new(
        src.scope(),
        src.revision(),
        rt.epoch(),
        &avail(),
        &ctx(),
        rt.params(),
    );
    let field = build_from_source(&src, &key, rt.params(), rt.keys(), &AtomicBool::new(false))
        .expect("terminal scope builds");
    assert_eq!(field.snapshot.node_count(), 3);
    assert_eq!(field.snapshot.meta().scope, doc_scope(1));
    assert_eq!(field.key.revision, 1);
    assert!(
        field
            .snapshot
            .identities
            .iter()
            .any(|id| id.role == SemRole::Terminal as u16 && id.redacted),
        "terminal structure remains present with content redacted"
    );
}

#[test]
fn key_mismatch_and_cancel_fail_closed() {
    let (rt, _rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let snap = fixture(1, 1);
    let source = ScopeSource::Fixture(snap, refs(1, &fixture(1, 1)));
    let mut req = request(&rt, source.clone(), &avail());
    req.key.scope = doc_scope(99);
    let reply = run_worker_job_sync(&rt, req);
    assert!(matches!(
        reply,
        ReprReply::Failed {
            err: ReprError::Internal,
            ..
        }
    ));

    let cancel = AtomicBool::new(true);
    let key = key_for(&fixture(1, 1), &rt);
    let params = FieldParams::v1();
    let err =
        build_from_source(&source, &key, &params, rt.keys(), &cancel).expect_err("cancelled build");
    assert_eq!(err, ReprError::Canceled);

    // Cooperative cancellation inside the pure field build through the public seam.
    let snap = fixture(1, 1);
    let check = || true;
    assert!(
        gorca_represent::build_field_with_cancel(&snap, avail(), ctx(), &params, &check).is_none()
    );
}

#[tokio::test]
async fn deadline_exceeded_returns_timeout_without_blocking() {
    let (rt, _rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), Duration::ZERO);
    // A large fixture guarantees the build cannot finish before the zero deadline is polled.
    let heavy = snapshot_with(
        doc_scope(1),
        1,
        vec![node(SemRole::Paragraph, 5, 0, 10, false); 100_000],
        &[],
    );
    let src = ScopeSource::Fixture(heavy.clone(), refs(1, &heavy));
    let req = request(&rt, src, &avail());
    let reply = tokio::time::timeout(Duration::from_secs(2), run_worker_job(req, &rt))
        .await
        .expect("worker returns on its own deadline");
    match reply {
        ReprReply::Failed { err, .. } => assert_eq!(err, ReprError::Timeout),
        other => panic!("expected timeout, got {other:?}"),
    }
    assert_eq!(rt.in_flight(), 0);
}

#[tokio::test]
async fn worker_coalesces_latest_request_per_scope() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let rx = rx.expect("queue");
    let (src1, _) = source(1, 1);
    let (src2, _) = source(1, 2);
    assert!(matches!(
        rt.lookup_or_request(src1, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let other: Availability = [Milli::ZERO, Milli::ONE, Milli::ZERO];
    assert!(matches!(
        rt.lookup_or_request(src2, rt.epoch(), &other, &ctx()),
        CacheLookup::Pending
    ));
    let (bg_tx, mut bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt.clone()));

    let first = tokio::time::timeout(Duration::from_secs(3), bg_rx.recv())
        .await
        .expect("worker reply")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = first else {
        panic!("expected representation reply");
    };
    match *reply {
        ReprReply::Built { key, .. } => assert_eq!(key.revision, 2),
        other => panic!("expected built latest revision, got {other:?}"),
    }
    // The superseded revision was coalesced before building: no second reply.
    assert!(
        tokio::time::timeout(Duration::from_millis(80), bg_rx.recv())
            .await
            .is_err()
    );
    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker stops on cancellation")
        .expect("worker task");
    assert_eq!(rt.in_flight(), 0);
}

#[test]
fn request_queue_is_bounded_under_a_storm() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("enabled runtime has a queue");
    for doc in 1..=u32::try_from(REPR_REQUEST_QUEUE).expect("queue fits u32") {
        let (src, _) = source(doc, 1);
        assert!(matches!(
            rt.lookup_or_request(src, rt.epoch(), &avail(), &ctx()),
            CacheLookup::Pending
        ));
    }
    let (src, _) = source(100, 1);
    assert!(matches!(
        rt.lookup_or_request(src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Failed(ReprError::Unavailable)
    ));
    let counters = rt.counters().snapshot();
    assert_eq!(
        counters.field_builds,
        u64::try_from(REPR_REQUEST_QUEUE).unwrap_or(u64::MAX)
    );
    assert_eq!(counters.field_failures, 1);
    let mut queued = 0usize;
    while rx.try_recv().is_ok() {
        queued += 1;
    }
    assert_eq!(queued, REPR_REQUEST_QUEUE);
}

#[tokio::test]
async fn worker_stops_on_cancellation_even_when_idle() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let rx = rx.expect("queue");
    let (bg_tx, _bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt));
    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("idle worker cancels")
        .expect("worker task");
}

#[test]
fn cache_budget_evicts_lru_and_counts_evictions() {
    let rt = RepresentationRuntime::cache_only(false, false);
    // One ~1.2 MiB field; 30 distinct scopes exceed the 32 MiB cap.
    let big = snapshot_with(
        doc_scope(1),
        1,
        vec![node(SemRole::Paragraph, 5, 0, 10, false); 30_000],
        &[],
    );
    let base =
        fixture_scope_field(&big, Vec::new(), rt.epoch(), &avail(), &ctx()).expect("base field");
    assert!(base.estimated_bytes() > 1_000_000);
    for i in 0..30u32 {
        let mut graph = big.clone();
        graph.scope = doc_scope(100 + i);
        graph.revision = 100 + u64::from(i);
        let key = fixture_key(&graph, rt.epoch(), &avail(), &ctx());
        let mut meta = *base.snapshot.meta();
        meta.scope = graph.scope;
        meta.revision = graph.revision;
        let snap = gorca_represent::FieldSnapshot {
            meta,
            ..(*base.snapshot).clone()
        };
        let field = Arc::new(ScopeField {
            key,
            snapshot: Arc::new(snap),
            targets: Arc::clone(&base.targets),
            rev: key.revision,
            epoch: rt.epoch(),
        });
        let evicted = rt.insert_ready(field);
        assert!(evicted <= 1);
    }
    assert!(rt.cached_bytes() <= FIELD_CACHE_BUDGET);
    assert!(rt.cached_entries() < 30);
    assert!(rt.counters().snapshot().field_evictions > 0);
    assert_eq!(rt.cached_bytes(), rt.shared.cache.lock().unwrap().bytes);
}

#[test]
fn drop_app_drops_only_that_apps_surfaces_and_counters_extra_is_content_free() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let app_a = AppId {
        connector: ConnectorId(1),
        serial: 1,
    };
    let app_b = AppId {
        connector: ConnectorId(1),
        serial: 2,
    };
    let mk = |app: AppId, local: u64| {
        let node_key = NodeKey {
            app,
            local: LocalId(local),
        };
        let graph = snapshot_with(
            GraphScope::Surface(node_key),
            1,
            vec![node(SemRole::Paragraph, 5, 0, 10, false)],
            &[],
        );
        let key = fixture_key(&graph, rt.epoch(), &avail(), &ctx());
        Arc::new(ScopeField {
            key,
            snapshot: Arc::new(gorca_represent::build_field(
                &graph,
                avail(),
                ctx(),
                rt.params(),
            )),
            targets: Vec::new().into(),
            rev: 1,
            epoch: rt.epoch(),
        })
    };
    let a = mk(app_a, 1);
    let b = mk(app_b, 2);
    let key_a = a.key;
    let key_b = b.key;
    rt.insert_ready(a);
    rt.insert_ready(b);
    assert_eq!(rt.cached_entries(), 2);
    rt.drop_app(app_a);
    assert_eq!(rt.cached_entries(), 1);
    assert!(matches!(rt.cached(&key_a), CacheLookup::Missing));
    assert!(matches!(rt.cached(&key_b), CacheLookup::Ready(_)));

    // Diagnostics contain counters and bytes only, never content or hashes.
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_field_builds = "));
    assert!(extra.contains("repr_field_bytes = "));
    assert!(!extra.contains("Paragraph"));
    assert!(!extra.contains("canary"));
    assert!(!extra.contains("name_hash"));
    rt.note_safe_off();
    assert!(rt.counters_extra().contains("repr_safe_off = 1"));
}

#[test]
fn reader_side_deadlines_expire_stuck_field_buildings_and_allow_retry() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("queue");
    let (src, _) = source(1, 3);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let first = rx.try_recv().expect("first request");
    {
        let mut cache = rt
            .shared
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = cache
            .entries
            .get_mut(&src.scope())
            .expect("building field entry");
        let crate::representation::FieldState::Building { deadline, .. } = &mut entry.state else {
            panic!("expected Building");
        };
        *deadline = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("instant supports one second back");
    }
    let failures_before = rt.counters().snapshot().field_failures;
    assert!(matches!(
        rt.lookup(&src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Failed(ReprError::Timeout)
    ));
    assert_eq!(
        rt.counters().snapshot().field_failures,
        failures_before + 1,
        "Reader-side expiry is counted once"
    );
    // The explicit request retries the expired entry and queues a fresh job.
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let retry = rx.try_recv().expect("retry request");
    assert_ne!(retry.job, first.job);
    assert!(retry.deadline > Instant::now());
}

#[test]
fn reader_side_deadlines_expire_stuck_related_build_and_query_requests() {
    let (rt, rx) =
        RepresentationRuntime::enabled(true, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let mut rx = rx.expect("queue");
    let (src, _) = source(1, 3);
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &ctx(),
            Some(ReviewNode::Desktop),
        ),
        RelatedLookup::Pending
    ));
    let _first = rx.try_recv().expect("related build request");
    rt.force_deadlines_past();
    let failures_before = rt.counters().snapshot().related_failures;
    assert!(matches!(
        rt.related_lookup(&src, rt.epoch(), &avail(), &ctx()),
        RelatedLookup::Failed(ReprError::Timeout)
    ));
    assert_eq!(
        rt.counters().snapshot().related_failures,
        failures_before + 1
    );
    assert!(matches!(
        rt.related_lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx(), None),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("related build retry");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    assert!(matches!(
        rt.related_query_or_request(&src, rt.epoch(), &avail(), &ctx(), 0),
        RelatedQueryLookup::Pending
    ));
    let _qreq = rx.try_recv().expect("related query request");
    rt.force_deadlines_past();
    assert!(matches!(
        rt.related_query(&src, rt.epoch(), &avail(), &ctx(), 0),
        RelatedQueryLookup::Failed(ReprError::Timeout)
    ));
    assert!(matches!(
        rt.related_query_or_request(&src, rt.epoch(), &avail(), &ctx(), 0),
        RelatedQueryLookup::Pending
    ));
    let _qretry = rx.try_recv().expect("related query retry");
}

async fn wait_active_job(rt: &RepresentationRuntime) {
    let start = Instant::now();
    loop {
        if rt
            .shared
            .active_job
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
        {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "job never became active"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn wait_blocking_cancelled(rt: &RepresentationRuntime, at_least: u64) {
    let start = Instant::now();
    while rt.test_blocking_cancelled() < at_least {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "detached blocking closure did not observe cancellation"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test]
async fn supervisor_abort_and_token_cancel_signal_detached_blocking_job() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        Duration::from_millis(20),
    );
    let rx = rx.expect("queue");
    let (bg_tx, mut bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt.clone()));
    let (src, _) = source(1, 1);

    // Stalled future simulating an executor that never polls the timeout arm; the supervisor's
    // abort_at path must still set the detached blocking job's cancel flag.
    rt.set_test_worker_fault(4);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let msg = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
        .await
        .expect("aborted job reply")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = msg else {
        panic!("expected representation reply");
    };
    match &*reply {
        ReprReply::Failed {
            err: ReprError::Timeout,
            ..
        } => {}
        other => panic!("expected timeout on abort, got {other:?}"),
    }
    assert!(rt.complete(&reply));
    wait_blocking_cancelled(&rt, 1).await;
    assert_eq!(rt.in_flight(), 0);

    // Token cancellation uses the same shared cancel flag for the detached blocking closure.
    rt.drop_scope(src.scope());
    rt.set_test_worker_fault(4);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    wait_active_job(&rt).await;
    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker stops on cancellation")
        .expect("worker task");
    wait_blocking_cancelled(&rt, 2).await;
    assert_eq!(rt.in_flight(), 0);
}

#[tokio::test]
async fn revocation_cancels_active_and_pending_jobs_and_observes_detached_blocking_stop() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        Duration::from_secs(5),
    );
    let rx = rx.expect("queue");
    let (bg_tx, mut bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt.clone()));
    let (src1, _) = source(1, 1);
    let (src2, _) = source(2, 1);

    rt.set_test_worker_fault(4);
    assert!(matches!(
        rt.lookup_or_request(src1.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    wait_active_job(&rt).await;
    // Dropping an unrelated scope must leave this active job and its blocking closure alone.
    rt.drop_scope(src2.scope());
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(rt.test_blocking_cancelled(), 0);
    assert!(rt.in_flight() > 0);

    // Queue a second (pending) scope, then revoke globally via a privacy-epoch bump.
    assert!(matches!(
        rt.lookup_or_request(src2.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let new_epoch = rt.bump_epoch();
    assert_eq!(new_epoch, Epoch(2));
    wait_blocking_cancelled(&rt, 1).await;
    let mut cancelled_scopes = Vec::new();
    for _ in 0..2 {
        let msg = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
            .await
            .expect("revoked job reply")
            .expect("channel open");
        let BackgroundMsg::Representation(reply) = msg else {
            panic!("expected representation reply");
        };
        match &*reply {
            ReprReply::Failed {
                err: ReprError::Canceled,
                key,
                ..
            } => cancelled_scopes.push(key.scope),
            other => panic!("expected canceled reply, got {other:?}"),
        }
        assert!(!rt.complete(&reply));
    }
    cancelled_scopes.sort_by_key(|s| match s {
        GraphScope::Document(DocId(id)) => *id,
        GraphScope::Desktop | GraphScope::Surface(_) => 0,
    });
    assert_eq!(cancelled_scopes, vec![doc_scope(1), doc_scope(2)]);
    assert_eq!(rt.in_flight(), 0);

    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker stops")
        .expect("worker task");
}

#[test]
fn related_cache_building_reservations_are_capped_and_keep_warm_ready() {
    let (rt, rx) = RepresentationRuntime::enabled_semantic_with_session(
        true,
        false,
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x33; 32]),
    );
    let mut rx = rx.expect("queue");
    let (src1, _) = source(1, 1);
    let (src2, _) = source(2, 1);
    let (src3, _) = source(3, 1);

    // Two pending builds for different scopes must never account above the 96 MiB cache cap.
    assert!(matches!(
        rt.related_lookup_or_request(src1.clone(), rt.epoch(), &avail(), &ctx(), None),
        RelatedLookup::Pending
    ));
    let _req1 = rx.try_recv().expect("build 1");
    assert!(matches!(
        rt.related_lookup_or_request(src2.clone(), rt.epoch(), &avail(), &ctx(), None),
        RelatedLookup::Pending
    ));
    let _req2 = rx.try_recv().expect("build 2");
    {
        let cache = rt
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            cache.bytes <= RELATED_CACHE_BUDGET,
            "two pending builds accounted {} > {RELATED_CACHE_BUDGET}",
            cache.bytes
        );
        let reserved: usize = cache
            .entries
            .values()
            .map(|entry| match entry.state {
                RelatedState::Building { reserved_bytes, .. } => reserved_bytes,
                _ => 0,
            })
            .sum();
        assert_eq!(reserved, cache.bytes);
        assert!(reserved <= RELATED_CACHE_BUDGET);
        // The first build reserves within the store budget; the second only takes headroom.
        let first = cache.entries.get(&doc_scope(1)).expect("scope 1 building");
        let second = cache.entries.get(&doc_scope(2)).expect("scope 2 building");
        assert!(matches!(
            first.state,
            RelatedState::Building { reserved_bytes, .. } if reserved_bytes <= DEFAULT_STORE_BUDGET
        ));
        assert!(matches!(
            second.state,
            RelatedState::Building { reserved_bytes, .. } if reserved_bytes == 0
        ));
    }
    // Drop the pending builds before testing a warm ready index beside a new pending build.
    rt.drop_scope(src1.scope());
    rt.drop_scope(src2.scope());
    for _ in 0..2 {
        let _ = rx.try_recv();
    }
    assert!(matches!(
        rt.related_lookup_or_request(src3.clone(), rt.epoch(), &avail(), &ctx(), None),
        RelatedLookup::Pending
    ));
    let req3 = rx.try_recv().expect("build 3");
    let reply = run_worker_job_sync(&rt, req3);
    assert!(
        matches!(reply, ReprReply::RelatedBuilt { .. }),
        "expected related build, got {reply:?}"
    );
    assert!(rt.complete(&reply));
    assert!(matches!(
        rt.related_lookup(&src3, rt.epoch(), &avail(), &ctx()),
        RelatedLookup::Ready(_)
    ));
    let warm_bytes = rt
        .shared
        .related_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .bytes;
    assert!(warm_bytes > 0);
    assert!(matches!(
        rt.related_lookup_or_request(src1.clone(), rt.epoch(), &avail(), &ctx(), None),
        RelatedLookup::Pending
    ));
    {
        let cache = rt
            .shared
            .related_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            cache.bytes <= RELATED_CACHE_BUDGET,
            "warm + pending accounted {} > {RELATED_CACHE_BUDGET}",
            cache.bytes
        );
        assert!(
            matches!(
                cache.entries.get(&src3.scope()).map(|e| &e.state),
                Some(RelatedState::Ready { .. })
            ),
            "new pending build must not evict a warm ready index"
        );
    }
}

#[test]
fn semantic_alt_cache_eviction_expiry_and_gauge_cover_all_states() {
    let field_key = FieldKey::new(
        doc_scope(1),
        1,
        Epoch(1),
        &avail(),
        &ctx(),
        &FieldParams::v1(),
    );
    let mk_key = |node: u32| SemanticAltKey {
        field: field_key,
        node,
        params_version: SEMANTIC_ALT_VERSION,
        content_version: CONTENT_INDEX_VERSION,
    };
    let now = Instant::now();
    let mut cache = SemanticAltCache::default();
    // A Ready entry is ranked above Failed/Pending victims.
    cache.entries.insert(
        mk_key(0),
        SemanticAltEntry {
            state: SemanticAltState::Ready(None),
            tick: 0,
        },
    );
    cache.bytes = cache.recompute_bytes();
    for node in 1..=8u32 {
        cache.insert_pending(
            mk_key(node),
            100 + u64::from(node),
            now + Duration::from_secs(1),
        );
    }
    cache.fail_in_flight(ReprError::Internal);
    let tiny = SemanticAltCache::entry_bytes() * 2;
    cache.evict_to_budget(tiny, None);
    assert!(cache.bytes <= tiny, "bytes {} > tiny {tiny}", cache.bytes);
    assert_eq!(cache.entries.len(), 2);
    assert!(
        cache.entries.contains_key(&mk_key(0)),
        "Ready kept over Failed"
    );
    // Even a keep-key that alone exceeds the budget cannot leave the cache over budget.
    cache.evict_to_budget(1, Some(mk_key(0)));
    assert_eq!(cache.bytes, 0);
    assert!(cache.entries.is_empty());

    // Expired Failed entries are dropped on lookup; Pending expiry converts then expires.
    cache.insert_pending(mk_key(20), 1, now);
    cache.fail_in_flight(ReprError::Internal);
    if let Some(entry) = cache.entries.get_mut(&mk_key(20))
        && let SemanticAltState::Failed { at, .. } = &mut entry.state
    {
        *at = now;
    }
    let (found, expired) = cache.lookup(&mk_key(20), now + SEMANTIC_ALT_FAILED_RETENTION);
    assert_eq!(found, SemanticAltLookup::Missing);
    assert!(expired);
    assert!(cache.entries.is_empty());
    assert_eq!(cache.bytes, 0);

    cache.insert_pending(mk_key(21), 2, now);
    let t2 = now + READER_DEADLINE_GRACE + Duration::from_secs(1);
    assert_eq!(cache.expire_due(t2), 1);
    assert!(matches!(
        cache.entries.get(&mk_key(21)).map(|e| &e.state),
        Some(SemanticAltState::Failed {
            err: ReprError::Timeout,
            ..
        })
    ));
    let t3 = t2 + SEMANTIC_ALT_FAILED_RETENTION + Duration::from_millis(1);
    assert_eq!(cache.expire_due(t3), 1);
    assert!(cache.entries.is_empty());
    assert_eq!(cache.bytes, 0);
    assert!(cache.next_deadline().is_none());

    // Runtime gauge exposes logical bytes/entries for the public side cache.
    let (rt, _rx) = RepresentationRuntime::enabled_semantic_with_session(
        false,
        false,
        true,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x55; 32]),
    );
    {
        let mut cache = rt
            .shared
            .semantic_alt_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert_pending(mk_key(30), 3, Instant::now() + Duration::from_secs(1));
    }
    assert_eq!(rt.semantic_alt_cache_entries(), 1);
    assert_eq!(
        rt.semantic_alt_cache_bytes(),
        SemanticAltCache::entry_bytes()
    );
}

#[tokio::test]
async fn supervised_worker_recovers_after_panicked_and_stalled_worker_tasks() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        Duration::from_millis(30),
    );
    let rx = rx.expect("queue");
    let (bg_tx, mut bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt.clone()));
    let (src, _) = source(1, 1);

    // A panicked worker task produces a typed failure and the supervisor starts a fresh one.
    rt.set_test_worker_fault(1);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let first = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
        .await
        .expect("panic reply")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = first else {
        panic!("expected representation reply");
    };
    assert!(matches!(
        *reply,
        ReprReply::Failed {
            err: ReprError::Internal,
            ..
        }
    ));
    assert!(rt.complete(&reply));
    assert!(matches!(
        rt.lookup(&src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Failed(ReprError::Internal)
    ));

    // The next request is built by a restarted worker.
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let second = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
        .await
        .expect("restarted reply")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = second else {
        panic!("expected representation reply");
    };
    assert!(matches!(*reply, ReprReply::Built { .. }));
    assert!(rt.complete(&reply));

    // A stalled worker task is aborted at the absolute deadline and the next job recovers.
    rt.drop_scope(src.scope());
    rt.set_test_worker_fault(2);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let third = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
        .await
        .expect("stalled job times out")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = third else {
        panic!("expected representation reply");
    };
    assert!(matches!(
        *reply,
        ReprReply::Failed {
            err: ReprError::Timeout,
            ..
        }
    ));
    assert!(rt.complete(&reply));
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let fourth = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
        .await
        .expect("recovered after stall")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = fourth else {
        panic!("expected representation reply");
    };
    assert!(matches!(*reply, ReprReply::Built { .. }));
    assert!(rt.complete(&reply));

    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker stops")
        .expect("worker task");
    assert_eq!(rt.in_flight(), 0);
}

#[tokio::test]
async fn outer_worker_supervisor_restarts_after_supervisor_exit() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        Duration::from_millis(250),
    );
    let rx = rx.expect("queue");
    let (src, _) = source(1, 1);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    rt.set_test_worker_fault(3);
    let (bg_tx, mut bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker_supervised(rx, bg_tx, token.clone(), rt.clone()));
    let start = Instant::now();
    let mut failed = false;
    while start.elapsed() < Duration::from_secs(2) {
        if matches!(
            rt.lookup(&src, rt.epoch(), &avail(), &ctx()),
            CacheLookup::Failed(ReprError::Internal)
        ) {
            failed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        failed,
        "in-flight field must fail when the supervisor exits"
    );
    assert_eq!(rt.in_flight(), 0);

    let mut queued = false;
    for _ in 0..200 {
        if matches!(
            rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
            CacheLookup::Pending
        ) {
            queued = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(queued, "restarted worker must accept a new request");
    let reply = tokio::time::timeout(Duration::from_secs(2), bg_rx.recv())
        .await
        .expect("restarted worker reply")
        .expect("channel open");
    let BackgroundMsg::Representation(reply) = reply else {
        panic!("expected representation reply");
    };
    assert!(matches!(*reply, ReprReply::Built { .. }));
    assert!(rt.complete(&reply));
    assert!(matches!(
        rt.lookup(&src, rt.epoch(), &avail(), &ctx()),
        CacheLookup::Ready(_)
    ));
    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("supervisor stops")
        .expect("supervisor task");
}

#[tokio::test]
async fn queued_request_deadline_is_absolute_while_a_stalled_job_runs() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        Duration::from_millis(250),
    );
    let rx = rx.expect("queue");
    let (bg_tx, mut bg_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt.clone()));
    let now = Instant::now();
    let mut first = request(&rt, source(1, 1).0, &avail());
    first.deadline = now + Duration::from_millis(120);
    let mut second = request(&rt, source(2, 1).0, &avail());
    second.deadline = now + Duration::from_millis(20);
    rt.set_test_worker_fault(2);
    let tx = {
        let guard = rt.shared.tx.lock().expect("worker tx mutex");
        guard.clone().expect("worker tx")
    };
    tx.try_send(first).expect("first queued");
    tx.try_send(second).expect("second queued");

    // The shorter-deadline queued request expires while the stalled job is still running.
    let a = tokio::time::timeout(Duration::from_secs(1), bg_rx.recv())
        .await
        .expect("queued timeout")
        .expect("channel open");
    let BackgroundMsg::Representation(a) = a else {
        panic!("expected representation reply");
    };
    assert!(matches!(
        *a,
        ReprReply::Failed {
            err: ReprError::Timeout,
            key,
            ..
        } if key.scope == doc_scope(2)
    ));
    let b = tokio::time::timeout(Duration::from_secs(1), bg_rx.recv())
        .await
        .expect("running timeout")
        .expect("channel open");
    let BackgroundMsg::Representation(b) = b else {
        panic!("expected representation reply");
    };
    assert!(matches!(
        *b,
        ReprReply::Failed {
            err: ReprError::Timeout,
            key,
            ..
        } if key.scope == doc_scope(1)
    ));
    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), worker).await;
    assert_eq!(rt.in_flight(), 0);
}

#[tokio::test]
async fn full_background_lane_marks_reply_in_shared_cache_instead_of_wedging() {
    let (rt, rx) =
        RepresentationRuntime::enabled(false, false, GraphKeys::process_keys(), FIELD_DEADLINE);
    let rx = rx.expect("queue");
    let (bg_tx, _bg_rx) = mpsc::channel(1);
    bg_tx
        .try_send(BackgroundMsg::PrivacyRevoked)
        .expect("bg lane full");
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_worker(rx, bg_tx, token.clone(), rt.clone()));
    let (src, _) = source(1, 1);
    assert!(matches!(
        rt.lookup_or_request(src.clone(), rt.epoch(), &avail(), &ctx()),
        CacheLookup::Pending
    ));
    let mut ready = false;
    for _ in 0..100 {
        if matches!(
            rt.lookup(&src, rt.epoch(), &avail(), &ctx()),
            CacheLookup::Ready(_)
        ) {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ready, "reply fallback completes the shared cache entry");
    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker stops")
        .expect("worker task");
    assert_eq!(rt.in_flight(), 0);
}
