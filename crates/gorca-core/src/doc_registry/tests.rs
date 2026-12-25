#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use gorca_config::profiles::{
    ExtSchema, ProfileCell, ProfileLoader, ProfileSnapshot, build_layers,
};
use gorca_doc_source_api::{WarmOutcome, WarmReport};
use gorca_model::{
    AppId, AppInfo, ConnectorId, ConnectorKind, DocDelta, LocalId, NodeKey, Role, SrcNode,
    SrcNodeId, StateSet,
};
use gorca_rt::{CancellationToken, mpsc};
use gorca_testkit::{FakeDocFactory, ScriptHandle, Seen, WarmScript};

use super::*;

fn app() -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial: 4,
    }
}

fn nk(n: u64) -> NodeKey {
    NodeKey {
        app: app(),
        local: LocalId(n),
    }
}

fn info() -> AppInfo {
    AppInfo {
        toolkit: Arc::from("Gecko"),
        app_name: Arc::from("Firefox"),
        pid: None,
        connector_kind: ConnectorKind::Fake,
        verified_shell: false,
        dump_complete: false,
        exe: None,
        evidence: Box::default(),
        same_uid: true,
        text_unit: gorca_model::TextUnit::Utf16Bom,
        text_insert_slack: 0,
        edit_quirks: gorca_model::EditQuirks::default(),
        page_events_settle_ms: 0,
        web_engine: gorca_model::WebEngine::None,
        root: None,
        sem_tables: None,
    }
}

fn page() -> Vec<DocDelta> {
    let n = |id: u64, role: Role, local: Option<u64>| SrcNode {
        id: SrcNodeId(id),
        role,
        states: StateSet::VISIBLE | StateSet::ENABLED,
        name: None,
        text: None,
        attrs: smallvec::SmallVec::default(),
        local: local.map(LocalId),
        rec: None,
        synth_role: gorca_model::testing::sem_role(role),
    };
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            n(1, Role::DocumentWeb, Some(11)),
            n(2, Role::Link, Some(12)),
        ]),
        DocDelta::Children {
            parent: SrcNodeId(1),
            children: [SrcNodeId(2)].into_iter().collect(),
        },
        DocDelta::Settled { batch: 1 },
    ]
}

struct Rig {
    tx: HubTx,
    factory: FakeDocFactory,
    join: Arc<WebJoin>,
    docs: Arc<DocDirectory>,
    notices: mpsc::Receiver<DocNotice>,
    profiles: Arc<ProfileCell>,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn rig(factory: FakeDocFactory) -> Rig {
    rig_with_profiles(factory, gorca_config::profiles::initial_snapshot())
}

fn rig_with_profiles(factory: FakeDocFactory, snapshot: ProfileSnapshot) -> Rig {
    rig_with_all(factory, snapshot, gorca_config::Settings::default())
}

fn rig_with_all(
    factory: FakeDocFactory,
    snapshot: ProfileSnapshot,
    settings: gorca_config::Settings,
) -> Rig {
    let (tx, rx) = hub_channel();
    let join = Arc::new(WebJoin::new());
    let docs = Arc::new(DocDirectory::new());
    let (ntx, notices) = mpsc::channel(64);
    let shutdown = CancellationToken::new();
    let profiles = Arc::new(ProfileCell::new(snapshot));
    let cfg = HubCfg {
        factory: Arc::new(factory.clone()),
        build_hold: Duration::from_millis(150),
        retry_unit: Duration::from_millis(20),
        join: Arc::clone(&join),
        docs: Arc::clone(&docs),
        notices: ntx,
        counters: Arc::new(DocCounters::default()),
        profiles: Arc::clone(&profiles),
        settings: Arc::new(arc_swap::ArcSwap::from_pointee(settings)),
        plugins: None,
        facts: crate::fact_runtime::FactEngine::new(false),
    };
    let task = tokio::spawn(run_hub(cfg, rx, shutdown.clone()));
    Rig {
        tx,
        factory,
        join,
        docs,
        notices,
        profiles,
        shutdown,
        task,
    }
}

fn snapshot_with_firefox_browse_off() -> ProfileSnapshot {
    let l = gorca_config::load(None, &gorca_config::Presets::builtin());
    let files = vec![(
        "nobrowse".to_owned(),
        "schema = 1\n[profile]\nname = \"NoBrowse\"\ntrigger = [{ app = { name = [\"Firefox\"] } }]\n[browse]\nenabled = false\n"
            .to_owned(),
    )];
    let mut loader = ProfileLoader::new();
    let b = build_layers(&l.patch, l.hash, &files, &ExtSchema::new(), &mut loader);
    assert!(b.diags.is_empty(), "{:?}", b.diags);
    ProfileSnapshot::new(b.set, b.base)
}

fn snapshot_with_site_profile() -> ProfileSnapshot {
    let l = gorca_config::load(None, &gorca_config::Presets::builtin());
    let files = vec![(
        "chat".to_owned(),
        "schema = 1\n[profile]\nname = \"Chat\"\ntrigger = [{ site = { app = { name = [\"Firefox\"] }, host = \"example.org\" } }]\n"
            .to_owned(),
    )];
    let mut loader = ProfileLoader::new();
    let b = build_layers(&l.patch, l.hash, &files, &ExtSchema::new(), &mut loader);
    assert!(b.diags.is_empty(), "{:?}", b.diags);
    ProfileSnapshot::new(b.set, b.base)
}

async fn notice(r: &mut Rig) -> DocNotice {
    tokio::time::timeout(Duration::from_secs(3), r.notices.recv())
        .await
        .expect("notice in time")
        .expect("open")
}

async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while !cond() {
        assert!(std::time::Instant::now() < end, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn start_app(r: &mut Rig) {
    r.tx.send(HubMsg::Appeared {
        app: app(),
        info: Box::new(info()),
    })
    .await
    .unwrap();
    r.tx.send(HubMsg::Ready { app: app() }).await.unwrap();
}

async fn created(r: &Rig) -> (NodeKey, ScriptHandle) {
    let f = r.factory.clone();
    let end = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(c) = f.take_created() {
            return c;
        }
        assert!(std::time::Instant::now() < end, "no source was created");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_web_app_is_announced_and_warmed_once_when_ready() {
    let f = FakeDocFactory::new(true, true);
    let mut r = rig(f.clone());
    r.tx.send(HubMsg::Appeared {
        app: app(),
        info: Box::new(info()),
    })
    .await
    .unwrap();
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(f.warm_calls(), 0, "not before the application is ready");
    r.tx.send(HubMsg::Ready { app: app() }).await.unwrap();
    until("warm-up", || f.warm_calls() == 1).await;
    assert_eq!(
        f.warm_hints(),
        vec![None],
        "no document known yet: it finds one"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(f.warm_calls(), 1, "once warm it is left alone");
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn an_app_without_a_document_yet_is_probed_again_with_backoff() {
    let f = FakeDocFactory::new(true, true);
    f.script_warm(vec![
        WarmScript {
            delay: Duration::ZERO,
            outcome: Ok(WarmOutcome::NoDocument),
        },
        WarmScript::default(),
    ]);
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    until("two warm-up attempts", || f.warm_calls() == 2).await;
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn focus_in_a_document_builds_it_and_the_reader_is_told_when_it_is_useful() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let (root, script) = created(&r).await;
    assert_eq!(root, nk(11));
    script.batches.send(page()).await.unwrap();
    let first = notice(&mut r).await;
    assert!(
        matches!(first, DocNotice::FirstUseful { app: a, .. } if a == app()),
        "{first:?}"
    );
    assert_eq!(r.docs.len(), 1);
    assert!(r.docs.by_root(nk(11)).is_some());
    assert!(r.join.get(nk(12)).is_some(), "the link is joined");
    // The same document is not built twice, but the Reader learns the node is inside it.
    r.tx.send(HubMsg::Ensure { focus: nk(101) }).await.unwrap();
    r.factory.map_document(nk(101), nk(11));
    // (map after send: the first locate may miss; ask again)
    r.tx.send(HubMsg::Ensure { focus: nk(101) }).await.unwrap();
    let mut saw_in_document = false;
    for _ in 0..4 {
        match tokio::time::timeout(Duration::from_secs(10), r.notices.recv()).await {
            Ok(Some(DocNotice::InDocument { focus, .. })) if focus == nk(101) => {
                saw_in_document = true;
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    assert!(saw_in_document);
    assert!(f.take_created().is_none(), "one document, one source");
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_node_in_no_document_is_reported_and_not_looked_up_twice() {
    let f = FakeDocFactory::new(true, false);
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    notice(&mut r).await;
    r.tx.send(HubMsg::Ensure { focus: nk(900) }).await.unwrap();
    assert_eq!(
        notice(&mut r).await,
        DocNotice::NoDocument { focus: nk(900) }
    );
    assert_eq!(f.locate_calls(), 1);
    r.tx.send(HubMsg::Ensure { focus: nk(900) }).await.unwrap();
    assert_eq!(
        notice(&mut r).await,
        DocNotice::NoDocument { focus: nk(900) }
    );
    assert_eq!(
        f.locate_calls(),
        1,
        "remembered: browser chrome stays cheap"
    );
    // A node of an application that never announced itself.
    let stranger = NodeKey {
        app: AppId {
            connector: ConnectorId(1),
            serial: 99,
        },
        local: LocalId(1),
    };
    r.tx.send(HubMsg::Ensure { focus: stranger }).await.unwrap();
    assert_eq!(
        notice(&mut r).await,
        DocNotice::NoDocument { focus: stranger }
    );
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn builds_wait_for_the_warm_up_but_not_forever_and_a_late_warm_rebuilds() {
    let f = FakeDocFactory::new(true, true);
    f.map_document(nk(100), nk(11));
    f.script_warm(vec![WarmScript {
        delay: Duration::from_millis(500),
        outcome: Ok(WarmOutcome::Done(WarmReport {
            ready: true,
            ..WarmReport::default()
        })),
    }]);
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    notice(&mut r).await;
    until("warm-up started", || f.warm_calls() == 1).await;
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        f.take_created().is_none(),
        "the build is held while the cache warms"
    );
    // After the hold (150 ms) it goes ahead without the warm-up; ...
    let (_, mut script) = created(&r).await;
    script.batches.send(page()).await.unwrap();
    notice(&mut r).await;
    // ... and when the warm-up finally succeeds the document is rebuilt once.
    let seen = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match script.seen.recv().await {
                Some(Seen::Rebuild) => return true,
                Some(_) => {}
                None => return false,
            }
        }
    })
    .await;
    assert_eq!(seen, Ok(true));
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn an_app_that_goes_away_takes_its_documents_with_it() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    notice(&mut r).await;
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let (_, script) = created(&r).await;
    script.batches.send(page()).await.unwrap();
    notice(&mut r).await;
    r.tx.send(HubMsg::Gone { app: app() }).await.unwrap();
    let mut gone = false;
    for _ in 0..3 {
        if matches!(notice(&mut r).await, DocNotice::Gone { .. }) {
            gone = true;
            break;
        }
    }
    assert!(gone);
    until("directory emptied", || r.docs.is_empty()).await;
    assert!(r.join.is_empty());
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_page_load_in_an_app_that_just_lost_its_document_is_adopted() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    f.map_document(nk(200), nk(21));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    notice(&mut r).await;
    // No document yet: a load-complete in a background tab builds nothing.
    r.tx.send(HubMsg::Loaded { node: nk(200) }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(f.take_created().is_none());
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let (_, script) = created(&r).await;
    script.batches.send(page()).await.unwrap();
    notice(&mut r).await;
    // The tab navigates: the source ends, then the new page reports load-complete.
    script.end.send(()).await.unwrap();
    assert!(matches!(notice(&mut r).await, DocNotice::Gone { .. }));
    until("directory emptied", || r.docs.is_empty()).await;
    r.tx.send(HubMsg::Loaded { node: nk(200) }).await.unwrap();
    let (root, _) = created(&r).await;
    assert_eq!(root, nk(21));
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_focus_miss_inside_a_mirrored_document_asks_it_to_repair() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    f.map_document(nk(101), nk(11));
    let mut r = rig(f.clone());
    let mut gecko = info();
    gecko.web_engine = gorca_model::WebEngine::Blink;
    r.tx.send(HubMsg::Appeared {
        app: app(),
        info: Box::new(gecko),
    })
    .await
    .unwrap();
    r.tx.send(HubMsg::Ready { app: app() }).await.unwrap();
    notice(&mut r).await;
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let (_, mut script) = created(&r).await;
    script.batches.send(page()).await.unwrap();
    notice(&mut r).await;
    // Node 101 is in the document the hub already mirrors, but the join does not know it.
    r.tx.send(HubMsg::Ensure { focus: nk(101) }).await.unwrap();
    let mut repaired = false;
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), script.seen.recv()).await {
            Ok(Some(Seen::Repair)) => {
                repaired = true;
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    assert!(repaired, "the document was not asked to repair");
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn an_application_whose_mode_row_says_no_buffer_is_not_a_web_application() {
    let f = FakeDocFactory::new(true, false);
    let mut r = rig(f.clone());
    let mut code = info();
    code.app_name = Arc::from("Code");
    r.tx.send(HubMsg::Appeared {
        app: app(),
        info: Box::new(code),
    })
    .await
    .unwrap();
    r.tx.send(HubMsg::Ready { app: app() }).await.unwrap();
    let got = tokio::time::timeout(Duration::from_millis(300), r.notices.recv()).await;
    assert!(got.is_err(), "no WebApp notice expected, got {got:?}");
    // Its focus is not looked up either: the Reader hears that there is no document.
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    assert_eq!(
        notice(&mut r).await,
        DocNotice::NoDocument { focus: nk(100) }
    );
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn an_x5_sensitive_app_document_is_created_secret_from_the_hub_settings() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig_with_all(
        f.clone(),
        gorca_config::profiles::initial_snapshot(),
        gorca_config::Settings::default(),
    );
    let mut vault = info();
    vault.app_name = Arc::from("KeePassXC");
    vault.exe = Some(Arc::from("keepassxc"));
    r.tx.send(HubMsg::Appeared {
        app: app(),
        info: Box::new(vault),
    })
    .await
    .unwrap();
    r.tx.send(HubMsg::Ready { app: app() }).await.unwrap();
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let (_, script) = created(&r).await;
    script.batches.send(page()).await.unwrap();
    let first = notice(&mut r).await;
    assert!(matches!(first, DocNotice::FirstUseful { .. }), "{first:?}");
    let (doc, _) = r.join.get(nk(12)).expect("other joined");
    let doc = r.docs.get(doc).expect("document handle");
    let all_secret = doc.read.with(|d| {
        d.preorder().all(|id| {
            d.node(id)
                .and_then(|v| v.data)
                .and_then(|m| m.sem.as_ref())
                .is_some_and(|e| e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
        })
    });
    assert!(all_secret, "every node of the X-5 document carries SECRET");
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn the_sources_always_read_the_document_address_for_input_profiles() {
    let site = snapshot_with_site_profile();
    assert!(site.set.has_site_profiles());
    // ADR-0032 UP-1: the input profile lookup and the toggle key on the site origin even
    // without a profile or site rule, so the address is always requested.
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    notice(&mut r).await;
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let _ = created(&r).await;
    assert!(f.report_url());
    r.shutdown.cancel();
    let _ = r.task.await;

    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    notice(&mut r).await;
    assert!(
        f.report_url(),
        "set by the hub before any document is located"
    );
    r.profiles.store(site);
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let _ = created(&r).await;
    assert!(f.report_url());
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn a_later_sensitive_appeared_notifies_an_open_document() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let (_, script) = created(&r).await;
    script.batches.send(page()).await.unwrap();
    let first = notice(&mut r).await;
    assert!(matches!(first, DocNotice::FirstUseful { .. }), "{first:?}");
    let doc = r.docs.of_app(app()).expect("open document");
    let visible = |doc: &crate::doc_actor::DocHandle| {
        doc.read.with(|d| {
            d.preorder().all(|id| {
                d.node(id)
                    .and_then(|v| v.data)
                    .and_then(|m| m.sem.as_ref())
                    .is_none_or(|e| !e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
            })
        })
    };
    assert!(visible(&doc), "the document starts visible");

    // The identity resolves to an X-5 sensitive application while the document is open and
    // idle: no further batch is sent.
    let mut vault = info();
    vault.app_name = Arc::from("KeePassXC");
    vault.exe = Some(Arc::from("keepassxc"));
    r.tx.send(HubMsg::Appeared {
        app: app(),
        info: Box::new(vault),
    })
    .await
    .unwrap();
    until("open document marked secret", || {
        !visible(&doc)
            && doc.read.with(|d| {
                d.preorder().all(|id| {
                    d.node(id)
                        .and_then(|v| v.data)
                        .and_then(|m| m.sem.as_ref())
                        .is_some_and(|e| e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET))
                })
            })
    })
    .await;
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn refresh_relatches_browse_enabled_per_app() {
    let off = snapshot_with_firefox_browse_off();
    let app_facts = gorca_config::profiles::AppFacts {
        name: "Firefox",
        exe: None,
        desktop_id: None,
    };
    assert!(!off.resolve_app(&app_facts).browse_enabled());
    assert!(
        gorca_config::profiles::initial_snapshot()
            .resolve_app(&app_facts)
            .browse_enabled()
    );
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });

    // A refresh after the profile turned browse off stops mirroring the app.
    r.profiles.store(off);
    r.tx.send(HubMsg::Relatch { app: app() }).await.unwrap();
    assert_eq!(notice(&mut r).await, DocNotice::WebAppOff { app: app() });
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    assert_eq!(
        notice(&mut r).await,
        DocNotice::NoDocument { focus: nk(100) }
    );
    assert!(
        f.take_created().is_none(),
        "no document was created while off"
    );

    // Turning it back on re-announces the app and lets documents be mirrored again.
    r.profiles.store(gorca_config::profiles::initial_snapshot());
    r.tx.send(HubMsg::Relatch { app: app() }).await.unwrap();
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let _ = created(&r).await;
    r.shutdown.cancel();
    let _ = r.task.await;
}

#[tokio::test]
async fn refresh_browse_enabled_off_cancels_open_documents() {
    let f = FakeDocFactory::new(true, false);
    f.map_document(nk(100), nk(11));
    let mut r = rig(f.clone());
    start_app(&mut r).await;
    assert_eq!(notice(&mut r).await, DocNotice::WebApp { app: app() });
    r.tx.send(HubMsg::Ensure { focus: nk(100) }).await.unwrap();
    let _ = created(&r).await;
    until("one document", || r.docs.len() == 1).await;

    r.profiles.store(snapshot_with_firefox_browse_off());
    r.tx.send(HubMsg::Relatch { app: app() }).await.unwrap();
    assert_eq!(notice(&mut r).await, DocNotice::WebAppOff { app: app() });
    until("the document left the directory", || r.docs.is_empty()).await;
    r.shutdown.cancel();
    let _ = r.task.await;
}
