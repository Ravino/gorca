#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gorca_doc_source_api::{Activity, web_attrs};
use gorca_model::{
    AppId, ConnectorId, DocAction, DocDelta, DocId, LocalId, NodeKey, Role, SrcNode, SrcNodeId,
    StateSet,
};
use gorca_rt::{CancellationToken, mpsc};
use gorca_testkit::{ScriptHandle, ScriptedDocSource, Seen};

use super::*;

fn app() -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial: 1,
    }
}

fn nk(n: u64) -> NodeKey {
    NodeKey {
        app: app(),
        local: LocalId(n),
    }
}

fn src(id: u64, role: Role, local: Option<u64>) -> SrcNode {
    SrcNode {
        id: SrcNodeId(id),
        role,
        states: StateSet::VISIBLE | StateSet::SHOWING | StateSet::ENABLED,
        name: None,
        text: None,
        attrs: smallvec::SmallVec::default(),
        local: local.map(LocalId),
        rec: None,
        synth_role: gorca_model::testing::sem_role(role),
    }
}

fn block(mut n: SrcNode) -> SrcNode {
    n.attrs.push((web_attrs::DISPLAY, Arc::from("block")));
    n
}

fn run_node(id: u64, t: &str) -> SrcNode {
    let mut n = src(id, Role::StaticText, None);
    n.text = Some(Arc::from(t));
    n
}

fn kids(parent: u64, ks: &[u64]) -> DocDelta {
    DocDelta::Children {
        parent: SrcNodeId(parent),
        children: ks.iter().map(|k| SrcNodeId(*k)).collect(),
    }
}

/// body(1) -> p(2) -> "hello"(3), a(4) -> "docs"(5)
fn first_batch() -> Vec<DocDelta> {
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            block(src(1, Role::DocumentWeb, Some(11))),
            block(src(2, Role::Paragraph, Some(12))),
            run_node(3, "hello "),
            src(4, Role::Link, Some(14)),
            run_node(5, "docs"),
        ]),
        kids(1, &[2]),
        kids(2, &[3, 4]),
        kids(4, &[5]),
        DocDelta::Settled { batch: 1 },
    ]
}

struct Rig {
    handle: DocHandle,
    script: ScriptHandle,
    join: Arc<WebJoin>,
    docs: Arc<DocDirectory>,
    notices: mpsc::Receiver<DocNotice>,
    counters: Arc<DocCounters>,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn rig() -> Rig {
    rig_with(super::repair::RepairPolicy::ALL)
}

fn rig_with(policy: super::repair::RepairPolicy) -> Rig {
    rig_full(policy, None)
}

fn rig_full(
    policy: super::repair::RepairPolicy,
    fuse: Option<gorca_doc_source_api::FuseSetup>,
) -> Rig {
    rig_full_with(policy, fuse, false)
}

fn rig_full_with(
    policy: super::repair::RepairPolicy,
    fuse: Option<gorca_doc_source_api::FuseSetup>,
    sensitive_app: bool,
) -> Rig {
    rig_with_security(policy, fuse, sensitive_app, None)
}

fn rig_with_security(
    policy: super::repair::RepairPolicy,
    fuse: Option<gorca_doc_source_api::FuseSetup>,
    sensitive_app: bool,
    security: Option<DocSecurity>,
) -> Rig {
    rig_with_security_plugins(policy, fuse, sensitive_app, security, None)
}

fn rig_with_security_plugins(
    policy: super::repair::RepairPolicy,
    fuse: Option<gorca_doc_source_api::FuseSetup>,
    sensitive_app: bool,
    security: Option<DocSecurity>,
    plugins: Option<DocPluginSpec>,
) -> Rig {
    let (source, script) = ScriptedDocSource::new();
    let source = match fuse {
        Some(f) => source.with_fuse(f),
        None => source,
    };
    let join = Arc::new(WebJoin::new());
    let docs = Arc::new(DocDirectory::new());
    let (ntx, notices) = mpsc::channel(32);
    let shutdown = CancellationToken::new();
    let counters = Arc::new(DocCounters::default());
    let (handle, fut) = prepare(DocActorSpec {
        doc: DocId(7),
        app: app(),
        root: nk(11),
        source: Box::new(source),
        join: Arc::clone(&join),
        directory: Arc::clone(&docs),
        notices: ntx,
        shutdown: shutdown.clone(),
        counters: Arc::clone(&counters),
        repair: policy,
        engine: gorca_model::WebEngine::None,
        sensitive_app,
        shell_prompt: false,
        security,
        plugins,
        facts: None,
    });
    docs.insert(handle.clone());
    Rig {
        handle,
        script,
        join,
        docs,
        notices,
        counters,
        shutdown,
        task: tokio::spawn(fut),
    }
}

async fn next_notice(r: &mut Rig) -> DocNotice {
    tokio::time::timeout(Duration::from_secs(3), r.notices.recv())
        .await
        .expect("notice in time")
        .expect("channel open")
}

async fn next_seen(r: &mut Rig) -> Seen {
    tokio::time::timeout(Duration::from_secs(3), r.script.seen.recv())
        .await
        .expect("request in time")
        .expect("channel open")
}

#[tokio::test]
async fn the_document_site_follows_the_reported_url_and_forgets_the_query() {
    use gorca_config::profiles::SiteAddress;
    use gorca_model::DocHint;
    let mut r = rig();
    let mut batch = first_batch();
    batch.insert(
        1,
        DocDelta::Hint(DocHint::RouteChanged {
            url: Arc::from("https://Example.COM:443/chat/room?token=secret#top"),
            nav_id: 1,
        }),
    );
    r.script.batches.send(batch).await.unwrap();
    assert_eq!(
        next_notice(&mut r).await,
        DocNotice::Site {
            doc: DocId(7),
            site: Some(SiteAddress {
                origin: Arc::from("https://example.com"),
                host: Arc::from("example.com"),
                path: Some(Arc::from("/chat/room")),
            }),
        }
    );
    assert!(matches!(
        next_notice(&mut r).await,
        DocNotice::FirstUseful { doc: DocId(7), .. }
    ));
    // A new navigation without a usable URL clears the site facts.
    let mut next = first_batch();
    for d in &mut next {
        if let DocDelta::Reset { nav_id, .. } = d {
            *nav_id = 2;
        }
    }
    next.insert(
        1,
        DocDelta::Hint(DocHint::RouteChanged {
            url: Arc::from("about:blank"),
            nav_id: 2,
        }),
    );
    r.script.batches.send(next).await.unwrap();
    assert_eq!(
        next_notice(&mut r).await,
        DocNotice::Site {
            doc: DocId(7),
            site: None,
        }
    );
}

#[tokio::test]
async fn a_stale_url_hint_from_an_older_navigation_is_ignored() {
    use gorca_config::profiles::SiteAddress;
    let mut r = rig();
    let mut first = first_batch();
    first.insert(
        1,
        DocDelta::Hint(DocHint::RouteChanged {
            url: Arc::from("https://old.example/a"),
            nav_id: 1,
        }),
    );
    r.script.batches.send(first).await.unwrap();
    assert_eq!(
        next_notice(&mut r).await,
        DocNotice::Site {
            doc: DocId(7),
            site: Some(SiteAddress {
                origin: Arc::from("https://old.example"),
                host: Arc::from("old.example"),
                path: Some(Arc::from("/a")),
            }),
        }
    );
    assert!(matches!(
        next_notice(&mut r).await,
        DocNotice::FirstUseful { doc: DocId(7), .. }
    ));
    // A new navigation clears the old address while its URL is still unknown.
    let mut second = first_batch();
    for d in &mut second {
        if let DocDelta::Reset { nav_id, .. } = d {
            *nav_id = 2;
        }
    }
    r.script.batches.send(second).await.unwrap();
    assert_eq!(
        next_notice(&mut r).await,
        DocNotice::Site {
            doc: DocId(7),
            site: None,
        }
    );
    // A late answer read for navigation 1 must not be attributed to navigation 2.
    r.script
        .batches
        .send(vec![DocDelta::Hint(DocHint::RouteChanged {
            url: Arc::from("https://old.example/stale"),
            nav_id: 1,
        })])
        .await
        .unwrap();
    let until = tokio::time::Instant::now() + Duration::from_millis(150);
    loop {
        match tokio::time::timeout_at(until, r.notices.recv()).await {
            Ok(Some(DocNotice::Site { .. })) => {
                panic!("a stale URL was attributed to the new navigation")
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    // The current navigation's URL is accepted.
    r.script
        .batches
        .send(vec![DocDelta::Hint(DocHint::RouteChanged {
            url: Arc::from("https://new.example/b"),
            nav_id: 2,
        })])
        .await
        .unwrap();
    let until = tokio::time::Instant::now() + Duration::from_secs(3);
    let notice = loop {
        match tokio::time::timeout_at(until, r.notices.recv()).await {
            Ok(Some(n @ DocNotice::Site { .. })) => break n,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => panic!("no site notice for the current navigation"),
        }
    };
    assert_eq!(
        notice,
        DocNotice::Site {
            doc: DocId(7),
            site: Some(SiteAddress {
                origin: Arc::from("https://new.example"),
                host: Arc::from("new.example"),
                path: Some(Arc::from("/b")),
            }),
        }
    );
}

#[tokio::test]
async fn a_settled_batch_is_published_and_joined_before_the_reader_is_told() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    assert_eq!(
        next_notice(&mut r).await,
        DocNotice::FirstUseful {
            doc: DocId(7),
            app: app()
        }
    );
    // JN-1: the join answers by the time the notice is out, and the node is in the snapshot.
    let (doc, id) = r.join.get(nk(14)).expect("link joined");
    assert_eq!(doc, DocId(7));
    r.handle.read.with(|d| {
        assert_eq!(d.node(id).map(|v| v.role), Some(gorca_model::SemRole::Link));
        assert_eq!(d.text_in(0, d.text_len()), "\nhello docs");
        assert!(d.validate().is_ok());
    });
    assert_eq!(r.counters.publishes.load(Ordering::Relaxed), 1);
    // A later batch is a `Changed`.
    let mut change = vec![
        DocDelta::Upsert(vec![run_node(3, "bye ")]),
        DocDelta::Settled { batch: 2 },
    ];
    r.script
        .batches
        .send(std::mem::take(&mut change))
        .await
        .unwrap();
    assert!(matches!(
        next_notice(&mut r).await,
        DocNotice::Changed { doc: DocId(7), .. }
    ));
    r.handle
        .read
        .with(|d| assert_eq!(d.text_in(0, d.text_len()), "\nbye docs"));
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_key_reissued_to_a_new_node_in_the_same_batch_names_the_new_node() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    let (_, old_link) = r.join.get(nk(14)).expect("old link joined");
    // The old link (local 14) is detached and a fresh link with the same local arrives in one batch.
    let next = vec![
        DocDelta::Upsert(vec![block(src(6, Role::Link, Some(14)))]),
        kids(2, &[3, 6]),
        DocDelta::Settled { batch: 2 },
    ];
    r.script.batches.send(next).await.unwrap();
    assert!(matches!(
        next_notice(&mut r).await,
        DocNotice::Changed { doc: DocId(7), .. }
    ));
    let (_, new_link) = r.join.get(nk(14)).expect("the key names the new node");
    assert_ne!(new_link, old_link);
    r.handle.read.with(|d| {
        assert!(d.is_attached(new_link));
        assert!(!d.contains(old_link));
    });
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn activity_and_actions_reach_the_source_by_its_own_ids() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    let (_, link) = r.join.get(nk(14)).unwrap();
    r.handle
        .ctl
        .send(DocCtl::Act {
            node: link,
            act: DocAction::Click,
        })
        .await
        .unwrap();
    assert_eq!(
        next_seen(&mut r).await,
        Seen::Action(SrcNodeId(4), DocAction::Click)
    );
    r.handle
        .ctl
        .send(DocCtl::Activity(Activity::Dormant))
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Activity(Activity::Dormant));
    r.handle.ctl.send(DocCtl::Rebuild).await.unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Rebuild);
    // An action on a node that is not in the document goes nowhere.
    r.handle
        .ctl
        .send(DocCtl::Act {
            node: DocNodeId::from_parts(999, 0),
            act: DocAction::Focus,
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), r.script.seen.recv())
            .await
            .is_err()
    );
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_selection_request_is_always_answered_even_when_its_node_is_gone() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    r.handle
        .ctl
        .send(DocCtl::Select {
            req: 7,
            node: DocNodeId::from_parts(999, 0),
            act: DocAction::ClearSelection,
        })
        .await
        .unwrap();
    assert!(matches!(
        next_notice(&mut r).await,
        DocNotice::SelectionDone {
            req: 7,
            outcome: crate::doc_actor::SelOutcome::Failed,
            ..
        }
    ));
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_batch_the_mirror_rejects_asks_the_source_for_a_rebuild_and_keeps_the_last_good_state() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    // The source names a child twice: a protocol violation (SL-3).
    r.script
        .batches
        .send(vec![kids(2, &[3, 3]), DocDelta::Settled { batch: 2 }])
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Rebuild);
    assert_eq!(r.counters.rejected.load(Ordering::Relaxed), 1);
    r.handle.read.with(|d| {
        assert!(d.validate().is_ok());
        assert_eq!(d.text_in(0, d.text_len()), "\nhello docs");
    });
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_source_that_ends_retires_the_document_and_leaves_no_key_behind() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    assert!(r.join.get(nk(12)).is_some());
    r.script.end.send(()).await.unwrap();
    assert_eq!(next_notice(&mut r).await, DocNotice::Gone { doc: DocId(7) });
    assert!(r.join.get(nk(12)).is_none(), "keys leave with the document");
    assert!(r.join.is_empty());
    assert!(r.docs.get(DocId(7)).is_none());
    let _ = r.task.await;
}

#[tokio::test]
async fn shutdown_ends_the_actor_and_its_source() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    r.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(3), r.task)
        .await
        .expect("actor stops")
        .unwrap();
    assert!(r.join.is_empty());
}

#[test]
fn the_join_replaces_and_removes_only_its_own_keys() {
    let j = WebJoin::new();
    let id = DocNodeId::from_parts(1, 0);
    j.set(nk(1), (DocId(1), id));
    j.set(nk(1), (DocId(2), id));
    assert_eq!(j.get(nk(1)).map(|v| v.0), Some(DocId(2)));
    j.remove(nk(1), DocId(1));
    assert!(j.get(nk(1)).is_some(), "another document owns it now");
    j.remove(nk(1), DocId(2));
    assert!(j.get(nk(1)).is_none());
}

/// A source that detaches a task holding its shutdown token (the frame wake does), then ends.
struct DetachingSource {
    stopped: Arc<std::sync::atomic::AtomicBool>,
    end: tokio::sync::oneshot::Receiver<()>,
}

impl gorca_doc_source_api::DocSource for DetachingSource {
    fn kind(&self) -> gorca_doc_source_api::SourceKind {
        gorca_doc_source_api::SourceKind::Atspi
    }

    fn caps(&self) -> gorca_doc_source_api::SourceCaps {
        ScriptedDocSource::new().0.caps()
    }

    fn attach(
        self: Box<Self>,
        ctx: gorca_doc_source_api::DocSourceCtx,
    ) -> gorca_rt::BoxFuture<'static, Result<(), gorca_doc_source_api::SourceError>> {
        Box::pin(async move {
            let ctx = ctx;
            let token = ctx.shutdown.clone();
            let stopped = Arc::clone(&self.stopped);
            tokio::spawn(async move {
                token.cancelled().await;
                stopped.store(true, Ordering::SeqCst);
            });
            let _ = self.end.await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_task_the_source_detached_stops_when_the_document_ends() {
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (end_tx, end) = tokio::sync::oneshot::channel();
    let join = Arc::new(WebJoin::new());
    let docs = Arc::new(DocDirectory::new());
    let (ntx, mut notices) = mpsc::channel(32);
    let shutdown = CancellationToken::new();
    let (handle, fut) = prepare(DocActorSpec {
        doc: DocId(7),
        app: app(),
        root: nk(11),
        source: Box::new(DetachingSource {
            stopped: Arc::clone(&stopped),
            end,
        }),
        join,
        directory: Arc::clone(&docs),
        notices: ntx,
        shutdown: shutdown.clone(),
        counters: Arc::new(DocCounters::default()),
        repair: super::repair::RepairPolicy::NONE,
        engine: gorca_model::WebEngine::None,
        sensitive_app: false,
        shell_prompt: false,
        security: None,
        plugins: None,
        facts: None,
    });
    docs.insert(handle.clone());
    let task = tokio::spawn(fut);
    end_tx.send(()).unwrap();
    // The document ends while the app, and so the actor's own shutdown, lives on.
    while let Some(n) = notices.recv().await {
        if n == (DocNotice::Gone { doc: DocId(7) }) {
            break;
        }
    }
    let _ = task.await;
    drop(handle);
    for _ in 0..100 {
        if stopped.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        stopped.load(Ordering::SeqCst),
        "the detached task outlived its document"
    );
    assert!(!shutdown.is_cancelled());
}

// ---- CHR-0 mirror freshness ------------------------------------------------------------------

async fn no_seen_within(r: &mut Rig, ms: u64) {
    let got = tokio::time::timeout(Duration::from_millis(ms), r.script.seen.recv()).await;
    assert!(got.is_err(), "no request expected, got {got:?}");
}

#[tokio::test]
async fn a_load_complete_repairs_a_mirrored_document_at_once() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    r.handle
        .ctl
        .send(DocCtl::Repair(repair::RepairReason::LoadComplete))
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_second_repair_waits_for_the_gap_the_first_one_earned() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    r.handle
        .ctl
        .send(DocCtl::Repair(repair::RepairReason::FocusMiss))
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    // The first repair found nothing to change: a guess right after it is held back (400 ms
    // doubled), then goes through on its own.
    r.handle
        .ctl
        .send(DocCtl::Repair(repair::RepairReason::FocusMiss))
        .await
        .unwrap();
    no_seen_within(&mut r, 400).await;
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_gecko_document_repairs_only_a_focus_it_still_misses_after_the_settle_period() {
    let mut r = rig_with(repair::RepairPolicy::for_engine(
        gorca_model::WebEngine::Gecko,
    ));
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    // The other triggers stay off: a refetch there only delays the incremental update.
    for why in [
        repair::RepairReason::LoadComplete,
        repair::RepairReason::Orphans,
        repair::RepairReason::Young,
    ] {
        r.handle.ctl.send(DocCtl::Repair(why)).await.unwrap();
    }
    no_seen_within(&mut r, 900).await;
    // A focus the mirror does not know: the incremental update gets its time, then the mirror is
    // refetched (an owner trace had rows the mirror never learned: Enter had nothing to click).
    r.handle
        .ctl
        .send(DocCtl::Repair(repair::RepairReason::FocusMiss))
        .await
        .unwrap();
    no_seen_within(&mut r, 400).await;
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_gecko_focus_miss_that_the_incremental_update_joined_is_not_repaired() {
    let mut r = rig_with(repair::RepairPolicy::for_engine(
        gorca_model::WebEngine::Gecko,
    ));
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    // The node is in the mirror by the time the settle period is over.
    r.handle.orphans.note_focus(nk(14));
    r.handle
        .ctl
        .send(DocCtl::Repair(repair::RepairReason::FocusMiss))
        .await
        .unwrap();
    no_seen_within(&mut r, 1200).await;
    // One it still does not know is repaired.
    r.handle.orphans.note_focus(nk(99));
    r.handle
        .ctl
        .send(DocCtl::Repair(repair::RepairReason::FocusMiss))
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_dormant_document_does_not_repair_and_requests_coalesce_into_one_control_message() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    r.handle
        .ctl
        .send(DocCtl::Activity(Activity::Dormant))
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Activity(Activity::Dormant));
    r.handle.request_repair(repair::RepairReason::LoadComplete);
    no_seen_within(&mut r, 500).await;
    // Awake again: a storm of requests reaches the source as one repair.
    r.handle
        .ctl
        .send(DocCtl::Activity(Activity::Awake))
        .await
        .unwrap();
    assert_eq!(next_seen(&mut r).await, Seen::Activity(Activity::Awake));
    for _ in 0..50 {
        r.handle.request_repair(repair::RepairReason::LoadComplete);
        r.handle.request_repair(repair::RepairReason::Orphans);
    }
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    no_seen_within(&mut r, 300).await;
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn events_on_unknown_nodes_repair_after_the_settle_period_only_if_still_unknown() {
    let mut r = rig_with(repair::RepairPolicy {
        young: false,
        ..repair::RepairPolicy::ALL
    });
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    // A node the join already knows is no orphan.
    r.handle.orphans.note(nk(14));
    no_seen_within(&mut r, 1500).await;
    // An unknown one is, but only after the settle period.
    r.handle.orphans.note(nk(99));
    no_seen_within(&mut r, 400).await;
    assert_eq!(next_seen(&mut r).await, Seen::RepairCheap);
    // The cheap look answered (the fake reports nothing fetched) while the orphan is still
    // unknown: the next orphan repair skips the look and refetches (D-2).
    r.handle.orphans.note(nk(99));
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_tiny_young_mirror_is_checked_at_two_seconds_unless_the_load_was_reported() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    no_seen_within(&mut r, 1500).await;
    assert_eq!(next_seen(&mut r).await, Seen::Repair);
    r.shutdown.cancel();
    let _ = r.task.await;
}

// ---- fusion in the writer (M22a-C2) --------------------------------------------------------------

mod fused {
    use gorca_fuse::{PrimarySlot, Profile, QuirkSet, Rules};
    use gorca_model::sem::{Group, GroupMask, SemRole, SrcRecord};

    use super::*;

    fn setup() -> gorca_doc_source_api::FuseSetup {
        let mut profile = Profile::new(&[PrimarySlot::P0, PrimarySlot::P1], Rules::aria());
        profile.default_role = SemRole::Generic;
        gorca_doc_source_api::FuseSetup {
            name: Arc::from("test"),
            profile,
            quirks: QuirkSet::default(),
        }
    }

    fn rec(role: SemRole, name: Option<&str>) -> Arc<SrcRecord> {
        let mut r = SrcRecord::default();
        r.sem.role = role;
        r.name = name.map(Arc::from);
        r.known = GroupMask::EMPTY;
        r.known.set(Group::Role, true);
        r.known.set(Group::Name, true);
        Arc::new(r)
    }

    fn with_rec(mut n: SrcNode, role: SemRole, name: Option<&str>) -> SrcNode {
        n.rec = Some(rec(role, name));
        n
    }

    /// body(1) -> p(2) -> "hello"(3), a(4) -> "docs"(5), with normalised records.
    fn batch() -> Vec<DocDelta> {
        vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_rec(
                    block(src(1, Role::DocumentWeb, Some(11))),
                    SemRole::DocumentWeb,
                    None,
                ),
                with_rec(
                    block(src(2, Role::Paragraph, Some(12))),
                    SemRole::Paragraph,
                    None,
                ),
                run_node(3, "hello "),
                with_rec(src(4, Role::Link, Some(14)), SemRole::Link, None),
                run_node(5, "docs"),
            ]),
            kids(1, &[2]),
            kids(2, &[3, 4]),
            kids(4, &[5]),
            DocDelta::Settled { batch: 1 },
        ]
    }

    fn sem_name(r: &Rig, local: u64) -> Option<String> {
        let (_, id) = r.join.get(nk(local))?;
        r.handle.read.with(|d| {
            d.node(id)
                .and_then(|v| v.data)
                .and_then(|m| m.sem.as_ref())
                .and_then(|e| e.name.as_deref().map(str::to_owned))
        })
    }

    fn sem_role(r: &Rig, local: u64) -> Option<SemRole> {
        let (_, id) = r.join.get(nk(local))?;
        r.handle.read.with(|d| {
            d.node(id)
                .and_then(|v| v.data)
                .and_then(|m| m.sem.as_ref())
                .map(|e| e.sem.role)
        })
    }

    #[tokio::test]
    async fn the_published_mirror_carries_the_fused_entries() {
        let mut r = rig_full(super::super::repair::RepairPolicy::ALL, Some(setup()));
        r.script.batches.send(batch()).await.unwrap();
        next_notice(&mut r).await;
        // Fused before the publish: the very first snapshot has the entries.
        assert_eq!(sem_role(&r, 14), Some(SemRole::Link));
        assert_eq!(sem_role(&r, 11), Some(SemRole::DocumentWeb));
        // The link has no name of its own: S3 named it from its content (the text run).
        assert_eq!(sem_name(&r, 14).as_deref(), Some("docs"));
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn x6_modal_password_mark_reports_secret_marked_after_publish() {
        use gorca_model::sem::SemFlags;
        let mut r = rig_full(super::super::repair::RepairPolicy::ALL, Some(setup()));
        let mut dialog = (*rec(SemRole::Dialog, Some("Unlock"))).clone();
        dialog.sem.flags = SemFlags::MODAL;
        dialog.known.set(Group::Flags, true);
        let mut dialog_node = block(src(2, Role::Dialog, Some(12)));
        dialog_node.rec = Some(Arc::new(dialog));
        let batch = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_rec(
                    block(src(1, Role::DocumentWeb, Some(11))),
                    SemRole::DocumentWeb,
                    None,
                ),
                dialog_node,
                with_rec(
                    src(3, Role::PasswordEntry, Some(13)),
                    SemRole::PasswordBox,
                    Some("Password"),
                ),
                with_rec(
                    block(src(4, Role::StaticText, Some(14))),
                    SemRole::StaticText,
                    Some("modal-canary"),
                ),
            ]),
            kids(1, &[2]),
            kids(2, &[3, 4]),
            DocDelta::Settled { batch: 1 },
        ];
        r.script.batches.send(batch).await.unwrap();
        let mut marked = false;
        let mut content = false;
        while !(marked && content) {
            match next_notice(&mut r).await {
                DocNotice::SecretMarked { doc } => {
                    assert_eq!(doc, DocId(7));
                    marked = true;
                }
                DocNotice::FirstUseful { .. } | DocNotice::Changed { .. } => content = true,
                DocNotice::Site { .. }
                | DocNotice::PrivateWindow { .. }
                | DocNotice::Gone { .. }
                | DocNotice::Policy { .. }
                | DocNotice::NoDocument { .. }
                | DocNotice::InDocument { .. }
                | DocNotice::WebApp { .. }
                | DocNotice::WebAppOff { .. }
                | DocNotice::Loaded { .. }
                | DocNotice::FocusFailed { .. }
                | DocNotice::ActionDone { .. }
                | DocNotice::Activated { .. }
                | DocNotice::ActivateFailed { .. }
                | DocNotice::ActionFailed { .. }
                | DocNotice::ActionNoAction { .. }
                | DocNotice::ActionDisplaced { .. }
                | DocNotice::Live { .. }
                | DocNotice::Label { .. }
                | DocNotice::Probed { .. }
                | DocNotice::SelectionDone { .. } => {}
            }
        }
        // The marked subtree is secret in the published mirror when the notice arrives.
        for local in [12, 13, 14] {
            let (_, id) = r.join.get(nk(local)).expect("joined node");
            r.handle.read.with(|d| {
                let v = d.node(id).expect("node");
                let e = v.data.and_then(|m| m.sem.clone()).expect("fused entry");
                assert!(
                    e.sem.flags.contains(SemFlags::SECRET),
                    "local {local} entry must carry SECRET"
                );
                assert!(
                    crate::speakable::secret(d, id),
                    "local {local} must be secret"
                );
            });
        }
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn a_change_in_a_childs_content_patches_the_parents_entry_without_an_upsert() {
        let mut r = rig_full(super::super::repair::RepairPolicy::ALL, Some(setup()));
        r.script.batches.send(batch()).await.unwrap();
        next_notice(&mut r).await;
        r.script
            .batches
            .send(vec![
                DocDelta::Upsert(vec![run_node(5, "pages")]),
                DocDelta::Settled { batch: 2 },
            ])
            .await
            .unwrap();
        assert!(matches!(
            next_notice(&mut r).await,
            DocNotice::Changed { .. }
        ));
        assert_eq!(sem_name(&r, 14).as_deref(), Some("pages"));
        r.handle.read.with(|d| assert!(d.validate().is_ok()));
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn a_forwarded_fact_fuses_in_the_writer_and_an_older_one_loses() {
        let mut r = rig_full(super::super::repair::RepairPolicy::ALL, Some(setup()));
        let mut b = batch();
        // Give the link a name of its own so the fact has something to beat.
        b[1] = DocDelta::Upsert(vec![
            with_rec(
                block(src(1, Role::DocumentWeb, Some(11))),
                SemRole::DocumentWeb,
                None,
            ),
            with_rec(
                block(src(2, Role::Paragraph, Some(12))),
                SemRole::Paragraph,
                None,
            ),
            run_node(3, "hello "),
            with_rec(src(4, Role::Link, Some(14)), SemRole::Link, Some("Docs")),
            run_node(5, "docs"),
        ]);
        r.script.batches.send(b).await.unwrap();
        next_notice(&mut r).await;
        assert_eq!(sem_name(&r, 14).as_deref(), Some("Docs"));
        let t = r.handle.timeline.load(Ordering::Acquire);
        assert_eq!(t, 1, "one batch was applied");
        // Issued after the batch: it wins. A fused entry is no content change: the Reader is not
        // told, the mirror just carries the new entry.
        r.handle
            .ctl
            .send(DocCtl::Fact {
                local: LocalId(14),
                rec: rec(SemRole::Link, Some("Fresh")),
                issued_at: t,
            })
            .await
            .unwrap();
        for _ in 0..100 {
            if sem_name(&r, 14).as_deref() == Some("Fresh") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(sem_name(&r, 14).as_deref(), Some("Fresh"));
        assert!(r.notices.try_recv().is_err(), "no content changed");
        // A later batch rewrites the node; a fact issued before that batch is older than it.
        r.script
            .batches
            .send(vec![
                DocDelta::Upsert(vec![with_rec(
                    src(4, Role::Link, Some(14)),
                    SemRole::Link,
                    Some("Batch"),
                )]),
                DocDelta::Settled { batch: 2 },
            ])
            .await
            .unwrap();
        next_notice(&mut r).await;
        assert_eq!(sem_name(&r, 14).as_deref(), Some("Batch"));
        r.handle
            .ctl
            .send(DocCtl::Fact {
                local: LocalId(14),
                rec: rec(SemRole::Link, Some("Stale")),
                issued_at: t,
            })
            .await
            .unwrap();
        // Facts about keys no join knows are dropped quietly.
        r.handle
            .ctl
            .send(DocCtl::Fact {
                local: LocalId(777),
                rec: rec(SemRole::Link, Some("Nobody")),
                issued_at: 99,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(sem_name(&r, 14).as_deref(), Some("Batch"));
        assert!(
            r.notices.try_recv().is_err(),
            "nothing changed, nothing to tell"
        );
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn a_source_without_fusion_tables_publishes_nodes_without_entries() {
        let mut r = rig();
        r.script.batches.send(batch()).await.unwrap();
        next_notice(&mut r).await;
        assert_eq!(sem_role(&r, 14), None);
        // A fact for such a document is ignored.
        r.handle
            .ctl
            .send(DocCtl::Fact {
                local: LocalId(14),
                rec: rec(SemRole::Link, Some("X")),
                issued_at: 1,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(sem_role(&r, 14), None);
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn x5_sensitive_app_documents_publish_secret_entries() {
        let mut r = rig_full_with(super::super::repair::RepairPolicy::ALL, Some(setup()), true);
        r.script.batches.send(batch()).await.unwrap();
        next_notice(&mut r).await;
        for local in [11, 12, 14] {
            let (_, id) = r.join.get(nk(local)).expect("joined node");
            r.handle.read.with(|d| {
                let v = d.node(id).expect("node");
                let e = v.data.and_then(|m| m.sem.clone()).expect("fused entry");
                assert!(
                    e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                    "local {local} entry must carry SECRET"
                );
                assert!(
                    crate::speakable::secret(d, id),
                    "local {local} must be secret under the shared question"
                );
            });
        }
        // Synthetic text runs are secret too and their text is masked.
        let masked = r.handle.read.with(|d| {
            let id = d
                .preorder()
                .find(|id| d.node(*id).and_then(|v| v.text) == Some("hello "))
                .expect("text node");
            let off = d.offset_of(id).expect("offset");
            crate::speakable::text_in(d, off, off + 5)
        });
        assert_eq!(masked, "\u{2022}".repeat(5));
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn x5_live_denylist_reload_marks_an_open_document_and_future_nodes() {
        let info_cell = Arc::new(arc_swap::ArcSwap::from_pointee(gorca_model::AppInfo {
            toolkit: Arc::from("scripted"),
            app_name: Arc::from("live-doc-app"),
            pid: None,
            connector_kind: gorca_model::ConnectorKind::Fake,
            verified_shell: false,
            dump_complete: false,
            exe: None,
            evidence: Box::default(),
            same_uid: true,
            text_unit: gorca_model::TextUnit::Scalar,
            text_insert_slack: 0,
            edit_quirks: gorca_model::EditQuirks::default(),
            page_events_settle_ms: 0,
            web_engine: gorca_model::WebEngine::None,
            root: None,
            sem_tables: None,
        }));
        let settings = Arc::new(arc_swap::ArcSwap::from_pointee(
            gorca_config::Settings::default(),
        ));
        let latch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let security = DocSecurity {
            settings: Arc::clone(&settings),
            info: Arc::clone(&info_cell),
            latch: Arc::clone(&latch),
        };
        let mut r = rig_with_security(
            super::super::repair::RepairPolicy::ALL,
            Some(setup()),
            false,
            Some(security),
        );
        r.script.batches.send(batch()).await.unwrap();
        next_notice(&mut r).await;
        for local in [11, 12, 14] {
            let (_, id) = r.join.get(nk(local)).expect("joined node");
            r.handle.read.with(|d| {
                assert!(
                    !crate::speakable::secret(d, id),
                    "local {local} is visible before the reload"
                );
            });
        }
        let loaded = gorca_config::load(
            Some("[security]\nsensitive_apps = [\"*live-doc-app*\"]\n"),
            &gorca_config::Presets::default(),
        );
        assert!(loaded.file_ok, "settings must parse: {:?}", loaded.diags);
        settings.store(Arc::new(loaded.settings));
        r.handle.ctl.send(DocCtl::SensitiveChanged).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let all_secret = r.handle.read.with(|d| {
                [11, 12, 14].iter().all(|local| {
                    let Some((_, id)) = r.join.get(nk(*local)) else {
                        return false;
                    };
                    crate::speakable::secret(d, id)
                })
            });
            if all_secret {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the open document was not marked secret after the live reload"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let masked = r.handle.read.with(|d| {
            let id = d
                .preorder()
                .find(|id| d.node(*id).and_then(|v| v.text) == Some("hello "))
                .expect("text node");
            let off = d.offset_of(id).expect("offset");
            crate::speakable::text_in(d, off, off + 5)
        });
        assert_eq!(masked, "\u{2022}".repeat(5));
        assert!(latch.load(Ordering::Acquire), "the shared latch stays set");

        // A node that arrives after the reload carries the shared secret mark in fusion too.
        let mut later = block(src(20, Role::Paragraph, Some(30)));
        later.name = Some(Arc::from("later-secret"));
        r.script
            .batches
            .send(vec![
                DocDelta::Upsert(vec![later]),
                kids(1, &[2, 20]),
                DocDelta::Settled { batch: 2 },
            ])
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let secret = r.handle.read.with(|d| {
                d.preorder().any(|id| {
                    d.node(id).and_then(|v| v.name) == Some("later-secret")
                        && crate::speakable::secret(d, id)
                })
            });
            if secret {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a node arriving after the reload must be secret"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.shutdown.cancel();
        let _ = r.task.await;
    }
    #[tokio::test]
    async fn x5_live_denylist_reload_masks_an_open_document_plugin() {
        use gorca_model::sem::{SemRole, SrcRecord};
        let info_cell = Arc::new(arc_swap::ArcSwap::from_pointee(gorca_model::AppInfo {
            toolkit: Arc::from("scripted"),
            app_name: Arc::from("live-plugin-app"),
            pid: None,
            connector_kind: gorca_model::ConnectorKind::Fake,
            verified_shell: false,
            dump_complete: false,
            exe: None,
            evidence: Box::default(),
            same_uid: true,
            text_unit: gorca_model::TextUnit::Scalar,
            text_insert_slack: 0,
            edit_quirks: gorca_model::EditQuirks::default(),
            page_events_settle_ms: 0,
            web_engine: gorca_model::WebEngine::None,
            root: None,
            sem_tables: None,
        }));
        let settings = Arc::new(arc_swap::ArcSwap::from_pointee(
            gorca_config::Settings::default(),
        ));
        let latch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let security = Some(DocSecurity {
            settings: Arc::clone(&settings),
            info: Arc::clone(&info_cell),
            latch: Arc::clone(&latch),
        });
        let (service, jobs) = crate::plugin_port::testing::svc(false);
        let plugins = Some(DocPluginSpec {
            service,
            app: Arc::from("live-plugin-app"),
            engine: 1,
            verified: true,
        });
        let mut r = rig_with_security_plugins(
            super::super::repair::RepairPolicy::ALL,
            Some(setup()),
            false,
            security,
            plugins,
        );
        let with_class = |mut n: SrcNode, class: &str| {
            let mut r2 = SrcRecord::default();
            r2.sem.role = SemRole::Button;
            r2.name = Some(Arc::from("AL Alice 15:00"));
            r2.class = Some(Arc::from(class));
            r2.known = gorca_model::sem::GroupMask::EMPTY;
            r2.known.set(gorca_model::sem::Group::Role, true);
            r2.known.set(gorca_model::sem::Group::Name, true);
            n.rec = Some(Arc::new(r2));
            n
        };
        let mut child = run_node(3, "Alice");
        child.local = Some(LocalId(13));
        let watch_doc = vec![
            DocDelta::Reset {
                root: SrcNodeId(1),
                nav_id: 1,
            },
            DocDelta::Upsert(vec![
                with_rec(
                    block(src(1, Role::DocumentWeb, Some(11))),
                    SemRole::DocumentWeb,
                    None,
                ),
                with_class(src(2, Role::Button, Some(12)), "watch"),
                child,
            ]),
            kids(1, &[2]),
            kids(2, &[3]),
            DocDelta::Settled { batch: 1 },
        ];
        r.script.batches.send(watch_doc).await.unwrap();
        next_notice(&mut r).await;
        assert_eq!(sem_name(&r, 12).as_deref(), Some("Alice!"));
        let before_jobs = *jobs.lock().unwrap();
        assert!(
            before_jobs >= 1,
            "the plugin observed the node before the reload"
        );

        let loaded = gorca_config::load(
            Some("[security]\nsensitive_apps = [\"*live-plugin-app*\"]\n"),
            &gorca_config::Presets::default(),
        );
        assert!(loaded.file_ok, "settings must parse: {:?}", loaded.diags);
        settings.store(Arc::new(loaded.settings));
        r.handle.ctl.send(DocCtl::SensitiveChanged).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let all_secret = r.handle.read.with(|d| {
                [12, 13].iter().all(|local| {
                    let Some((_, id)) = r.join.get(nk(*local)) else {
                        return false;
                    };
                    crate::speakable::secret(d, id)
                })
            });
            if all_secret {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the open document was not marked secret after the live reload"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_ne!(
            sem_name(&r, 12).as_deref(),
            Some("Alice!"),
            "the plugin-derived name must be retracted by the reload"
        );
        // The row was masked: a later child update no longer triggers the watch.
        let mut later = run_node(3, "Bob");
        later.id = SrcNodeId(3);
        r.script
            .batches
            .send(vec![
                DocDelta::Upsert(vec![later]),
                DocDelta::Settled { batch: 2 },
            ])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            *jobs.lock().unwrap(),
            before_jobs,
            "the masked row's watch was invalidated"
        );
        assert!(latch.load(Ordering::Acquire), "the shared latch stays set");
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn x10_private_window_hint_marks_the_document_secret_before_first_content() {
        let mut r = rig_full_with(
            super::super::repair::RepairPolicy::ALL,
            Some(setup()),
            false,
        );
        let window = nk(900);
        let mut ds = vec![DocDelta::Hint(gorca_model::DocHint::PrivateWindow {
            window,
        })];
        ds.extend(batch());
        r.script.batches.send(ds).await.unwrap();
        let mut got_window = false;
        let mut got_first = false;
        while !(got_window && got_first) {
            let n = next_notice(&mut r).await;
            if let DocNotice::PrivateWindow { doc, window: w } = &n {
                assert_eq!(*doc, DocId(7));
                assert_eq!(*w, window);
                got_window = true;
            }
            if matches!(&n, DocNotice::FirstUseful { .. }) {
                got_first = true;
            }
        }
        for local in [11, 12, 14] {
            let (_, id) = r.join.get(nk(local)).expect("joined node");
            r.handle.read.with(|d| {
                let v = d.node(id).expect("node");
                let e = v.data.and_then(|m| m.sem.clone()).expect("fused entry");
                assert!(
                    e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
                    "local {local} entry must carry SECRET in the first publish"
                );
                assert!(
                    crate::speakable::secret(d, id),
                    "local {local} must be secret under the shared question"
                );
            });
        }
        let masked = r.handle.read.with(|d| {
            let id = d
                .preorder()
                .find(|id| d.node(*id).and_then(|v| v.text) == Some("hello "))
                .expect("text node");
            let off = d.offset_of(id).expect("offset");
            crate::speakable::text_in(d, off, off + 5)
        });
        assert_eq!(masked, "\u{2022}".repeat(5));
        // A node arriving after the hint is secret too, and the hint is not reported twice.
        let mut later = block(src(20, Role::Paragraph, Some(30)));
        later.name = Some(Arc::from("later-private"));
        r.script
            .batches
            .send(vec![
                DocDelta::Hint(gorca_model::DocHint::PrivateWindow { window }),
                DocDelta::Upsert(vec![later]),
                kids(1, &[2, 20]),
                DocDelta::Settled { batch: 2 },
            ])
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let whole = r.handle.read.with(|d| {
                [11, 12, 14, 30].iter().all(|local| {
                    let Some((_, id)) = r.join.get(nk(*local)) else {
                        return false;
                    };
                    crate::speakable::secret(d, id)
                })
            });
            if whole {
                break;
            }
            assert!(Instant::now() < deadline, "later node must be secret");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let extra = tokio::time::timeout(Duration::from_millis(120), r.notices.recv()).await;
        assert!(
            !matches!(extra, Ok(Some(DocNotice::PrivateWindow { .. }))),
            "the private window notice must not repeat: {extra:?}"
        );
        r.shutdown.cancel();
        let _ = r.task.await;
    }

    #[tokio::test]
    async fn x10_a_late_private_window_hint_marks_existing_content_and_future_nodes() {
        let mut r = rig_full_with(
            super::super::repair::RepairPolicy::ALL,
            Some(setup()),
            false,
        );
        r.script.batches.send(batch()).await.unwrap();
        next_notice(&mut r).await;
        for local in [11, 12, 14] {
            let (_, id) = r.join.get(nk(local)).expect("joined node");
            r.handle
                .read
                .with(|d| assert!(!crate::speakable::secret(d, id)));
        }
        let window = nk(901);
        r.script
            .batches
            .send(vec![
                DocDelta::Hint(gorca_model::DocHint::PrivateWindow { window }),
                DocDelta::Settled { batch: 2 },
            ])
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let all_secret = r.handle.read.with(|d| {
                [11, 12, 14].iter().all(|local| {
                    let Some((_, id)) = r.join.get(nk(*local)) else {
                        return false;
                    };
                    crate::speakable::secret(d, id)
                })
            });
            if all_secret {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "existing document nodes were not marked secret"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        loop {
            if let DocNotice::PrivateWindow { doc, window: w } = next_notice(&mut r).await {
                assert_eq!(doc, DocId(7));
                assert_eq!(w, window);
                break;
            }
        }
        // Content published after the late hint is secret as well.
        let mut later = block(src(21, Role::Paragraph, Some(31)));
        later.name = Some(Arc::from("after-late-private"));
        r.script
            .batches
            .send(vec![
                DocDelta::Upsert(vec![later]),
                kids(1, &[2, 21]),
                DocDelta::Settled { batch: 3 },
            ])
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let secret = r.handle.read.with(|d| {
                d.preorder().any(|id| {
                    d.node(id).and_then(|v| v.name) == Some("after-late-private")
                        && crate::speakable::secret(d, id)
                })
            });
            if secret {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a node arriving after the late hint must be secret"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        r.shutdown.cancel();
        let _ = r.task.await;
    }
}

#[tokio::test]
async fn a_burst_of_label_requests_never_blocks_or_drops_an_action() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    let (_, link) = r.join.get(nk(14)).unwrap();
    // A Tab auto-repeat: far more label requests than there are action slots.
    for req in 0..64 {
        r.handle
            .ctl
            .send(DocCtl::Label {
                req,
                node: link,
                role: gorca_model::sem::SemRole::TextBox,
            })
            .await
            .unwrap();
    }
    r.handle
        .ctl
        .send(DocCtl::Act {
            node: link,
            act: DocAction::Focus,
        })
        .await
        .unwrap();
    // The focus request reaches the source however many labels came before it.
    let mut got = false;
    for _ in 0..80 {
        match tokio::time::timeout(Duration::from_secs(2), r.script.seen.recv()).await {
            Ok(Some(Seen::Action(SrcNodeId(4), DocAction::Focus))) => {
                got = true;
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    assert!(got, "the Focus action was dropped behind label requests");
    r.shutdown.cancel();
    let _ = r.task.await;
}

/// Sends one act and returns the notices that follow it (the actor is given a moment).
async fn act_and_collect(r: &mut Rig, node: DocNodeId, act: DocAction) -> Vec<DocNotice> {
    r.handle.ctl.send(DocCtl::Act { node, act }).await.unwrap();
    let mut out = Vec::new();
    while let Ok(Some(n)) = tokio::time::timeout(Duration::from_millis(150), r.notices.recv()).await
    {
        out.push(n);
    }
    out
}

#[tokio::test]
async fn only_a_refused_click_asks_for_the_pointer_fallback_and_it_names_the_node() {
    let mut r = rig();
    r.script.batches.send(first_batch()).await.unwrap();
    next_notice(&mut r).await;
    let (_, link) = r.join.get(nk(14)).unwrap();
    // The source lists no action: the click is refused, and the notice carries the node.
    *r.script.action_error.lock().unwrap() = Some(gorca_doc_source_api::SourceError::Refused);
    let got = act_and_collect(&mut r, link, DocAction::Click).await;
    assert!(
        got.iter()
            .any(|n| matches!(n, DocNotice::ActionNoAction { node, .. } if *node == link)),
        "{got:?}"
    );
    // A refused Focus, and a click that failed another way, never ask for it.
    let got = act_and_collect(&mut r, link, DocAction::Focus).await;
    assert!(
        !got.iter()
            .any(|n| matches!(n, DocNotice::ActionNoAction { .. })),
        "{got:?}"
    );
    for e in [
        gorca_doc_source_api::SourceError::Timeout,
        gorca_doc_source_api::SourceError::Gone,
    ] {
        *r.script.action_error.lock().unwrap() = Some(e);
        let got = act_and_collect(&mut r, link, DocAction::Click).await;
        assert!(
            !got.iter()
                .any(|n| matches!(n, DocNotice::ActionNoAction { .. })),
            "{got:?}"
        );
    }
    r.shutdown.cancel();
    let _ = r.task.await;
}
