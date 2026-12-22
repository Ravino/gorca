// SPDX-License-Identifier: GPL-3.0-or-later
//! The naive reference strategy against a fake application on an isolated bus (no real desktop).
//! Skips (and passes) when the harness prerequisites are missing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use gorca_connector_api::BackendError;
use gorca_dbus::drain::local_id;
use gorca_model::{AppId, ConnectorId, NodeKey, PropMask};
use gorca_rt::{BudgetClass, Clock, Deadline};
use gorca_testkit::harness::{FakeApp, Session};

use super::{CallCx, Caller, FetchCounters, RawBatch, Resolved, strategy};
use crate::paths::PathTable;

const BASE: &str = "/org/a11y/atspi/accessible";
const ROOT: &str = "/org/a11y/atspi/accessible/root";

struct Rig {
    cx: CallCx,
    app: FakeApp,
    session: Session,
}

fn dl() -> Deadline {
    Deadline::after(&Clock::System, Duration::from_secs(5))
}

fn node_path(i: u64) -> String {
    if i == 0 {
        ROOT.to_owned()
    } else {
        format!("{BASE}/{i}")
    }
}

async fn rig(args: &[&str]) -> Option<Rig> {
    if let Some(why) = Session::unavailable_reason() {
        eprintln!("SKIPPED (harness unavailable): {why}");
        return None;
    }
    let session = Session::start().expect("isolated session");
    let app = FakeApp::start(&session, args).expect("fake app");
    let bus = app.bus_name().expect("bus name").to_owned();
    let conn = crate::session::connect(session.a11y_address(), dl())
        .await
        .expect("connect");
    let appid = AppId {
        connector: ConnectorId(1),
        serial: 1,
    };
    let paths = Arc::new(PathTable::new());
    let cx = CallCx {
        caller: Caller::new(conn, Arc::from(bus)),
        paths,
        app: appid,
        counters: Arc::new(FetchCounters::default()),
    };
    Some(Rig { cx, app, session })
}

fn resolved(cx: &CallCx, i: u64) -> Resolved {
    let path = node_path(i);
    let key = NodeKey {
        app: cx.app,
        local: local_id(&path),
    };
    cx.paths.insert(key, &path);
    Resolved {
        key,
        path: Arc::from(path),
    }
}

fn names(b: &RawBatch) -> Vec<String> {
    b.nodes
        .iter()
        .map(|(_, r)| r.name.clone().unwrap_or_default())
        .collect()
}

fn run<F: std::future::Future<Output = ()>>(f: F) {
    gorca_testkit::harness::run_bounded(2, std::time::Duration::from_secs(300), f);
}

const TREE: &[&str] = &["--scenario", "tree", "--nodes", "40", "--fanout", "3"];

#[test]
fn fetch_reports_what_was_asked_in_have() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let n = resolved(&r.cx, 5);
        let want =
            PropMask::PRESENT | PropMask::PARENT | PropMask::CHILDREN | PropMask::DESCRIPTION;
        let raw = strategy::fetch(&r.cx, &n, want, dl()).await.unwrap();
        assert_eq!(raw.name.as_deref(), Some("node-5"));
        assert!(
            raw.have
                .contains(PropMask::ROLE | PropMask::STATES | PropMask::NAME)
        );
        assert!(raw.have.contains(PropMask::PARENT | PropMask::CHILDREN));
        assert_eq!(
            raw.parent,
            Some(NodeKey {
                app: r.cx.app,
                local: local_id(&node_path(1))
            }),
            "node 5's parent is node 1 (fanout 3)"
        );
        assert_eq!(
            raw.child_count,
            Some(3),
            "node 5 has children 16, 17 and 18"
        );
        // A narrower want carries less, and says so.
        let raw = strategy::fetch(&r.cx, &n, PropMask::NAME, dl())
            .await
            .unwrap();
        assert!(!raw.have.contains(PropMask::PARENT));
        assert!(raw.parent.is_none());
    });
}

/// M22a C1a: `ATTRS` is one more pipelined call of the same batch, marked in `have` only when
/// asked for; attributes nothing reads (the fake app answers `id` only) are not kept.
#[test]
fn fetch_asks_for_attributes_only_when_wanted() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let n = resolved(&r.cx, 5);
        let raw = strategy::fetch(&r.cx, &n, PropMask::PRESENT | PropMask::ATTRS, dl())
            .await
            .unwrap();
        assert!(raw.have.contains(PropMask::ATTRS));
        assert!(raw.attrs.is_empty(), "`id` is dropped: {:?}", raw.attrs);
        // AP-8 / M3: the AT-SPI AccessibleId property is read as the row's dom_id.
        assert_eq!(raw.accessible_id.as_deref(), Some("fake-5"));
        assert_eq!(
            crate::decode::source_record(&raw).dom_id.as_deref(),
            Some("fake-5")
        );
        // M3-1: the default/PRESENT fetch (focus, prefetch) also carries the AccessibleId in
        // the row's record, without asking for ATTRS.
        let raw = strategy::fetch(&r.cx, &n, PropMask::PRESENT, dl())
            .await
            .unwrap();
        assert!(!raw.have.contains(PropMask::ATTRS));
        assert_eq!(raw.accessible_id.as_deref(), Some("fake-5"));
        assert_eq!(
            crate::decode::source_record(&raw).dom_id.as_deref(),
            Some("fake-5")
        );
    });
}

/// U-1: a slow `GetAttributes` never delays the fetch beyond the grace; the node comes back
/// without `ATTRS` in `have` (so it stays partial and is revalidated).
#[test]
fn a_slow_attributes_call_does_not_delay_the_fetch() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        r.app
            .cmd(r#""cmd":"hang","mode":"delay","ms":100,"methods":["GetAttributes"]"#)
            .expect("configure the delay");
        let n = resolved(&r.cx, 5);
        let t = std::time::Instant::now();
        let raw = strategy::fetch(&r.cx, &n, PropMask::PRESENT | PropMask::ATTRS, dl())
            .await
            .unwrap();
        let took = t.elapsed();
        assert!(
            took < Duration::from_millis(60),
            "the fetch waited for the slow call: {took:?}"
        );
        assert!(!raw.have.contains(PropMask::ATTRS));
        assert_eq!(raw.name.as_deref(), Some("node-5"));
    });
}

#[test]
fn child_snapshots_returns_the_range_with_parent_links_and_records_paths() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let root = resolved(&r.cx, 0);
        let b = strategy::child_snapshots(&r.cx, &root, 0..10, PropMask::PRESENT, dl())
            .await
            .unwrap();
        assert_eq!(names(&b), ["node-1", "node-2", "node-3"]);
        assert!(b.nodes.iter().all(|(_, n)| n.parent == Some(root.key)));
        // M3-1: child snapshots carry AccessibleId -> dom_id without ATTRS.
        assert!(b.nodes.iter().all(|(_, n)| {
            n.accessible_id.is_some()
                && crate::decode::source_record(n).dom_id.as_deref() == n.accessible_id.as_deref()
        }));
        for (k, _) in &b.nodes {
            assert!(r.cx.paths.get(*k).is_some(), "paths come from replies");
        }
        let b = strategy::child_snapshots(&r.cx, &root, 1..2, PropMask::PRESENT, dl())
            .await
            .unwrap();
        assert_eq!(names(&b), ["node-2"]);
    });
}

#[test]
fn ancestry_climbs_to_the_root_and_truncates_at_the_depth() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let leaf = resolved(&r.cx, 13);
        let b = strategy::ancestry(&r.cx, &leaf, 10, PropMask::PRESENT, dl())
            .await
            .unwrap();
        // 13 -> 4 -> 1 -> 0 (the application root).
        assert_eq!(b.nodes.len(), 4, "{:?}", names(&b));
        assert!(!b.truncated);
        assert_eq!(b.nodes[0].1.name.as_deref(), Some("node-13"));
        assert_eq!(b.nodes[1].1.name.as_deref(), Some("node-4"));
        // M3-1: ANCESTORS path carries AccessibleId too.
        for (_, raw) in &b.nodes {
            assert!(raw.accessible_id.is_some(), "missing id on {:?}", raw.name);
            assert_eq!(
                crate::decode::source_record(raw).dom_id.as_deref(),
                raw.accessible_id.as_deref()
            );
        }
        let b = strategy::ancestry(&r.cx, &leaf, 1, PropMask::PRESENT, dl())
            .await
            .unwrap();
        assert_eq!(b.nodes.len(), 2);
        assert!(b.truncated);
    });
}

#[test]
fn subtree_is_breadth_first_and_bounded() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let root = resolved(&r.cx, 0);
        let b = strategy::subtree(&r.cx, &root, 1000, dl()).await.unwrap();
        assert_eq!(b.nodes.len(), 40);
        assert!(!b.truncated);
        // M3-1: subtree rows carry AccessibleId -> dom_id.
        assert!(b.nodes.iter().all(|(_, n)| {
            n.accessible_id.is_some()
                && crate::decode::source_record(n).dom_id.as_deref() == n.accessible_id.as_deref()
        }));
        let b = strategy::subtree(&r.cx, &root, 7, dl()).await.unwrap();
        assert_eq!(b.nodes.len(), 7);
        assert!(b.truncated);
        // Known child lists were recorded for expanded nodes.
        assert!(b.nodes[0].1.children.is_some());
    });
}

#[test]
fn cache_dump_decodes_the_whole_app_and_records_paths() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let b = strategy::cache_dump(&r.cx, 65_536, dl()).await.unwrap();
        assert_eq!(b.nodes.len(), 40);
        assert!(!b.truncated);
        let leaf = b
            .nodes
            .iter()
            .find(|(_, n)| n.name.as_deref() == Some("node-13"))
            .unwrap();
        assert_eq!(
            leaf.1.have,
            PropMask::CACHE_ITEM | PropMask::ACCESSIBLE_ID,
            "decoded item plus the authoritative AccessibleId read"
        );
        assert!(leaf.1.parent.is_some());
        assert_eq!(
            r.cx.paths.get(leaf.0).as_deref(),
            Some(node_path(13).as_str())
        );
        // M3-1: cache dump enriches items with AccessibleId (bounded lookups) so rows match
        // accessible-id watches; GetItems itself has no such property.
        assert_eq!(leaf.1.accessible_id.as_deref(), Some("fake-13"));
        assert_eq!(
            crate::decode::source_record(&leaf.1).dom_id.as_deref(),
            Some("fake-13")
        );
        assert!(b.nodes.iter().all(|(_, n)| n.accessible_id.is_some()));
        let b = strategy::cache_dump(&r.cx, 5, dl()).await.unwrap();
        assert_eq!(b.nodes.len(), 5);
        assert!(b.truncated);
    });
}

/// M3-2: a slow `AccessibleId` never discards the attributes that already arrived, and a slow
/// `GetAttributes` never discards a fast `AccessibleId`; each optional call has its own grace.
#[test]
fn slow_optional_calls_keep_each_other_s_result() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        r.app
            .cmd(r#""cmd":"hang","mode":"delay","ms":100,"methods":["Get:AccessibleId"]"#)
            .expect("configure the delay");
        let n = resolved(&r.cx, 5);
        let t = std::time::Instant::now();
        let raw = strategy::fetch(&r.cx, &n, PropMask::PRESENT | PropMask::ATTRS, dl())
            .await
            .unwrap();
        let took = t.elapsed();
        assert!(took < Duration::from_millis(60), "waited: {took:?}");
        assert!(
            raw.have.contains(PropMask::ATTRS),
            "fast attributes were discarded when AccessibleId was slow"
        );
        assert!(raw.accessible_id.is_none(), "slow id is absent, not fatal");

        // Reverse: slow GetAttributes, fast AccessibleId.
        r.app
            .cmd(r#""cmd":"hang","mode":"delay","ms":100,"methods":["GetAttributes"]"#)
            .expect("configure the delay");
        let t = std::time::Instant::now();
        let raw = strategy::fetch(&r.cx, &n, PropMask::PRESENT | PropMask::ATTRS, dl())
            .await
            .unwrap();
        let took = t.elapsed();
        assert!(took < Duration::from_millis(60), "waited: {took:?}");
        assert!(!raw.have.contains(PropMask::ATTRS));
        assert_eq!(raw.accessible_id.as_deref(), Some("fake-5"));
    });
}

/// M2-2: `ancestry` stops at a document boundary (`Document` 82, `DocumentWeb` 95,
/// `InternalFrame` 28), includes the boundary node itself so the core can fuse the boundary,
/// and marks the batch truncated; `subtree` never descends into a boundary.
#[test]
fn ancestry_and_subtree_stop_at_document_boundaries() {
    run(async {
        let Some(mut r) = rig(&["--scenario", "review"]).await else {
            return;
        };
        // Pre-order ids below the application root: 1 window, then three boundaries (2 web,
        // 4 document, 6 iframe) each with one button child (3, 5, 7).
        let body = r#""cmd":"build","coord":"window","tree":{"name":"Win","role":"frame","extents":[0,0,400,300],"children":[
{"name":"Web","role":95,"children":[{"name":"web-child","role":43}]},
{"name":"Doc","role":82,"children":[{"name":"doc-child","role":43}]},
{"name":"Frame","role":28,"children":[{"name":"frame-child","role":43}]}]}"#;
        r.app.cmd(&body.replace('\n', "")).expect("build");
        for (leaf, leaf_name, boundary_name) in [
            (3u64, "web-child", "Web"),
            (5, "doc-child", "Doc"),
            (7, "frame-child", "Frame"),
        ] {
            let n = resolved(&r.cx, leaf);
            let b = strategy::ancestry(&r.cx, &n, 10, PropMask::PRESENT, dl())
                .await
                .unwrap();
            assert_eq!(
                names(&b),
                vec![leaf_name.to_owned(), boundary_name.to_owned()],
                "ancestry for {leaf}"
            );
            assert!(b.truncated, "boundary stops the climb for {leaf}");
            assert_eq!(b.nodes[0].0, n.key);
            // Every row still carries AccessibleId (M3-1) including the boundary row.
            assert!(b.nodes.iter().all(|(_, raw)| raw.accessible_id.is_some()));
        }
        // `subtree` from the window includes the boundary rows but not their children.
        let root = resolved(&r.cx, 1);
        let b = strategy::subtree(&r.cx, &root, 1000, dl()).await.unwrap();
        let got = names(&b);
        assert_eq!(got, ["Win", "Web", "Doc", "Frame"], "{got:?}");
        // A boundary root itself is not expanded.
        let web = resolved(&r.cx, 2);
        let b = strategy::subtree(&r.cx, &web, 1000, dl()).await.unwrap();
        assert_eq!(names(&b), ["Web"]);
        assert!(b.nodes[0].1.children.is_none());
    });
}

/// Hostile refs (foreign bus names, null, self, dangling) never reach the mirror: the walk
/// goes on and the bad ones are dropped.
#[test]
fn hostile_refs_are_dropped_and_counted() {
    run(async {
        let Some(r) = rig(&[
            "--scenario",
            "tree",
            "--nodes",
            "40",
            "--fanout",
            "3",
            "--malformed",
            "bad_refs",
        ])
        .await
        else {
            return;
        };
        let root = resolved(&r.cx, 0);
        let b = strategy::subtree(&r.cx, &root, 1000, dl()).await.unwrap();
        for (k, _) in &b.nodes {
            assert_eq!(k.app, r.cx.app, "never a key of another app");
        }
        assert!(b.nodes.len() <= 40);
        assert!(
            r.cx.counters.snapshot().foreign_refs > 0,
            "some of the corrupted refs named another bus name"
        );
    });
}

/// SF-5 / AS-1: a second application peer on the same isolated bus has its own bus name; the
/// connector's `resolve_ref` refuses its references even with a valid path, counts them as
/// foreign, and every NodeKey from subtree/ancestry carries only the first app's id.
#[test]
fn a_second_peer_on_the_same_session_is_never_resolved() {
    run(async {
        let Some(r) = rig(&[
            "--scenario",
            "tree",
            "--nodes",
            "40",
            "--fanout",
            "3",
            "--malformed",
            "bad_refs",
        ])
        .await
        else {
            return;
        };
        let mut peer = FakeApp::start(&r.session, &["--scenario", "review"]).expect("peer app");
        let body = r#""cmd":"build","coord":"window","tree":{"name":"peer-secret","role":"frame","extents":[0,0,100,100],"children":[{"name":"peer-child","role":"push button"}]}"#;
        peer.cmd(body).expect("peer tree");
        let peer_bus = peer.bus_name().expect("peer bus").to_owned();
        let peer_path = "/org/a11y/atspi/accessible/1";
        assert_ne!(peer_bus, r.cx.caller.bus_name());
        assert!(
            r.cx.resolve_ref(&peer_bus, peer_path).is_none(),
            "another peer's bus name is never resolved"
        );
        let before = r.cx.counters.snapshot().foreign_refs;
        assert!(r.cx.key_of_ref(&peer_bus, peer_path).is_none());
        assert!(r.cx.counters.snapshot().foreign_refs > before);
        // Even the same path string on our own bus is a distinct key/app, never the peer's.
        let root = resolved(&r.cx, 0);
        let b = strategy::subtree(&r.cx, &root, 1000, dl()).await.unwrap();
        assert!(
            b.nodes
                .iter()
                .all(|(k, n)| { k.app == r.cx.app && n.name.as_deref() != Some("peer-secret") })
        );
        let leaf = resolved(&r.cx, 13);
        let a = strategy::ancestry(&r.cx, &leaf, 10, PropMask::PRESENT, dl())
            .await
            .unwrap();
        assert!(a.nodes.iter().all(|(k, _)| k.app == r.cx.app));
    });
}

#[test]
fn a_dead_node_is_gone_and_an_unknown_key_is_unresolved() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let ghost = resolved(&r.cx, 9999);
        let e = strategy::fetch(&r.cx, &ghost, PropMask::PRESENT, dl()).await;
        assert!(
            matches!(e, Err(BackendError::Gone | BackendError::Protocol(_))),
            "{e:?}"
        );
        // An unknown key of this app is `Unresolved`.
        let key = NodeKey {
            app: r.cx.app,
            local: local_id("/never/seen"),
        };
        assert!(matches!(
            super::resolve(&r.cx, key),
            Err(BackendError::Unresolved)
        ));
        // Even a key present in the shared table for another app is refused: the connection
        // belongs to `cx.app`, so a foreign key must never reach it (SF-2).
        let foreign_app = AppId {
            connector: r.cx.app.connector,
            serial: r.cx.app.serial.saturating_add(1),
        };
        let foreign = NodeKey {
            app: foreign_app,
            local: key.local,
        };
        r.cx.paths.insert(foreign, "/never/seen");
        assert!(r.cx.paths.get(foreign).is_some());
        assert!(matches!(
            super::resolve(&r.cx, foreign),
            Err(BackendError::Unresolved)
        ));
        let _ = BudgetClass::Interactive;
    });
}

/// F12: strategy code (which an arm replaces) must not be able to reach the raw connection or
/// `call_method`, or it could bypass the shadow-mode allowlist.
#[test]
fn strategy_sources_cannot_reach_the_raw_connection() {
    fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() && name.starts_with("strategy") {
                sources(&p, out);
            } else if p.is_file()
                && name.starts_with("strategy")
                && p.extension().is_some_and(|x| x == "rs")
                && let Ok(t) = std::fs::read_to_string(&p)
            {
                out.push((name, t));
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fetch");
    let mut found = Vec::new();
    sources(&root, &mut found);
    // strategy.rs itself, and any strategy/ directory or strategy_*.rs an arm adds. The tests
    // of this reference strategy are excluded: they build a connection to talk to a fake app.
    found.retain(|(n, _)| !n.contains("_tests"));
    assert!(!found.is_empty(), "no strategy sources found");
    for (name, text) in &found {
        for banned in ["call_method", ".conn", "zbus::Connection", "gorca_dbus::"] {
            assert!(
                !text.contains(banned),
                "{name} names `{banned}`: strategies may only use the operations of `Caller`"
            );
        }
    }
}

fn id_of(reply: &str) -> u64 {
    // The reply carries the request id too; the node id is the one inside "path".
    let path = reply.find("/accessible/").expect("path in reply");
    let tail = &reply[path + "/accessible/".len()..];
    let end = tail.find('"').expect("closing quote");
    tail[..end].parse().expect("numeric node id")
}

const LABEL: u32 = 29;
const BUTTON: u32 = 43;
const PANEL: u32 = 39;
const ALERT: u32 = 2;
const COMBO_BOX: u32 = 11;
const DIALOG: u32 = 16;

fn add(r: &mut Rig, parent: u64, role: u32, name: &str, extra: &str) -> u64 {
    let body = format!(
        "\"cmd\":\"add_child\",\"parent\":{parent},\"role\":{role},\"name\":\"{name}\"{extra}"
    );
    id_of(&r.app.cmd(&body).expect("add_child"))
}

async fn name_of(r: &Rig, id: u64) -> Option<String> {
    let n = resolved(&r.cx, id);
    strategy::fetch(&r.cx, &n, PropMask::NAME, dl())
        .await
        .unwrap()
        .name
}

/// An unnamed button takes the name of its `labelled-by` target.
#[test]
fn an_unnamed_node_is_named_by_its_labelled_by_target() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        let label = add(&mut r, 1, LABEL, "Files", "");
        let b = add(&mut r, 1, BUTTON, "", &format!(",\"labelled_by\":{label}"));
        assert_eq!(name_of(&r, b).await.as_deref(), Some("Files"));
    });
}

/// With no relation, the names of the label children are joined (bounded depth and count).
#[test]
fn an_unnamed_node_is_named_by_its_label_children() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        let b = add(&mut r, 1, BUTTON, "", "");
        add(&mut r, b, LABEL, "Open", "");
        add(&mut r, b, LABEL, "Files", "");
        assert_eq!(name_of(&r, b).await.as_deref(), Some("Open Files"));
    });
}

/// a4: a container role never takes a name from its subtree (accname 2F applies to roles that
/// allow name from content). A nameless panel (a focused scroll container) stays nameless; its
/// `labelled_by` target still names it.
#[test]
fn a_nameless_panel_is_not_named_by_its_content() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        let p = add(&mut r, 1, PANEL, "", "");
        add(&mut r, p, LABEL, "Alice", "");
        add(&mut r, p, LABEL, "Bob", "");
        assert!(name_of(&r, p).await.is_none_or(|n| n.is_empty()));
        let label = add(&mut r, 1, LABEL, "Chats", "");
        let named = add(&mut r, 1, PANEL, "", &format!(",\"labelled_by\":{label}"));
        assert_eq!(name_of(&r, named).await.as_deref(), Some("Chats"));
    });
}

/// a4 review: roles that really are named by their label children keep the fallback (GTK4
/// drop-down, dialog, alert).
#[test]
fn dialogs_alerts_and_drop_downs_keep_their_content_names() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        for role in [ALERT, COMBO_BOX, DIALOG] {
            let n = add(&mut r, 1, role, "", "");
            add(&mut r, n, LABEL, "Save changes?", "");
            assert_eq!(
                name_of(&r, n).await.as_deref(),
                Some("Save changes?"),
                "raw role {role}"
            );
        }
    });
}

/// A nameless child with only text is read through the Text interface; a node with nothing
/// to say stays unnamed (no invented name).
#[test]
fn text_children_name_a_node_and_an_empty_one_stays_empty() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        let b = add(&mut r, 1, BUTTON, "", "");
        add(&mut r, b, LABEL, "", ",\"text\":\"Terminal\"");
        assert_eq!(name_of(&r, b).await.as_deref(), Some("Terminal"));
        let empty = add(&mut r, 1, BUTTON, "", "");
        assert!(name_of(&r, empty).await.is_none_or(|n| n.is_empty()));
    });
}

/// The descendant search is bounded: a wide unnamed subtree is cut at the node budget.
#[test]
fn the_descendant_label_search_is_bounded() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        let b = add(&mut r, 1, BUTTON, "", "");
        for i in 0..20 {
            add(&mut r, b, LABEL, &format!("w{i}"), "");
        }
        let name = name_of(&r, b).await.unwrap_or_default();
        assert_eq!(
            name.split(' ').count(),
            super::strategy::LABEL_SEARCH_NODES as usize
        );
    });
}

const PASSWORD: u32 = 40;
const ENTRY: u32 = 79;

/// A password field inside a nameless button, or behind its `labelled-by`, never becomes the
/// button's name (neither its name nor its text is read); a plain label beside it still does.
#[test]
fn a_password_field_never_leaks_into_a_name() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        // Descendant chain: button > [password(text), label].
        let b = add(&mut r, 1, BUTTON, "", "");
        add(&mut r, b, PASSWORD, "", ",\"text\":\"hunter2\"");
        assert!(name_of(&r, b).await.is_none_or(|n| n.is_empty()));
        add(&mut r, b, LABEL, "Sign in", "");
        let name = name_of(&r, b).await.unwrap_or_default();
        assert_eq!(name, "Sign in");
        assert!(!name.contains("hunter2"));
        // Deeper: button > panel > password.
        let b2 = add(&mut r, 1, BUTTON, "", "");
        let panel = add(&mut r, b2, 39, "", "");
        add(&mut r, panel, PASSWORD, "", ",\"text\":\"hunter2\"");
        assert!(name_of(&r, b2).await.is_none_or(|n| n.is_empty()));
        // Relation: labelled-by a password field (named or not).
        let pw = add(&mut r, 1, PASSWORD, "Secret", ",\"text\":\"hunter2\"");
        let b3 = add(&mut r, 1, BUTTON, "", &format!(",\"labelled_by\":{pw}"));
        assert!(name_of(&r, b3).await.is_none_or(|n| n.is_empty()));
        // The password field itself gets no fallback name.
        let pw2 = add(&mut r, 1, PASSWORD, "", ",\"text\":\"hunter2\"");
        add(&mut r, pw2, LABEL, "leak", "");
        assert!(name_of(&r, pw2).await.is_none_or(|n| n.is_empty()));
    });
}

/// Text is lent only by label-like, non-editable leaves: an entry's contents are never a name.
#[test]
fn an_editable_entry_lends_no_text_to_a_name() {
    run(async {
        let Some(mut r) = rig(TREE).await else { return };
        let b = add(&mut r, 1, BUTTON, "", "");
        add(&mut r, b, ENTRY, "", ",\"text\":\"private note\"");
        assert!(name_of(&r, b).await.is_none_or(|n| n.is_empty()));
    });
}

/// R3-M1: a fetch that asks for `PARENT` reports the parent link and the `PARENT` bit on both
/// an ordinary child and the application root (whose parent is the desktop on another bus); a
/// foreign parent ref is dropped without `PARENT`, so the core keeps that node opaque.
#[test]
fn fetch_reports_parent_ancestry_and_leaves_foreign_parents_unresolved() {
    run(async {
        let Some(r) = rig(TREE).await else { return };
        let root = resolved(&r.cx, 0);
        let raw = strategy::fetch(&r.cx, &root, PropMask::PRESENT | PropMask::PARENT, dl())
            .await
            .unwrap();
        assert!(
            raw.have.contains(PropMask::PARENT),
            "root parent read answered"
        );
        assert!(
            raw.parent.is_none(),
            "the application root has no in-app parent"
        );
        let n = resolved(&r.cx, 5);
        let raw = strategy::fetch(&r.cx, &n, PropMask::PRESENT | PropMask::PARENT, dl())
            .await
            .unwrap();
        assert!(raw.have.contains(PropMask::PARENT));
        assert_eq!(
            raw.parent,
            Some(NodeKey {
                app: r.cx.app,
                local: local_id(&node_path(1))
            })
        );

        // Corrupted (foreign) parent refs: the node stays parentless WITHOUT the PARENT bit.
        let Some(r) = rig(&[
            "--scenario",
            "tree",
            "--nodes",
            "40",
            "--fanout",
            "3",
            "--malformed",
            "bad_refs",
        ])
        .await
        else {
            return;
        };
        let mut foreign_seen = 0;
        for i in 1..=30u64 {
            let raw = strategy::fetch(
                &r.cx,
                &resolved(&r.cx, i),
                PropMask::PRESENT | PropMask::PARENT,
                dl(),
            )
            .await
            .unwrap();
            if raw.parent.is_none() && !raw.have.contains(PropMask::PARENT) {
                foreign_seen += 1;
            }
            if raw.parent.is_none() {
                assert!(
                    !raw.have.contains(PropMask::PARENT),
                    "a foreign parent must not claim resolved ancestry (node {i})"
                );
            }
        }
        assert!(
            foreign_seen > 0,
            "the corrupted refs produced foreign parents"
        );
    });
}

/// R3-S2: `cache_dump` AccessibleId enrichment is capped at 512 items and bounded by its own
/// short budget: a 600-item dump enriches only the first 512, and a toolkit that hangs on
/// `AccessibleId` cannot stall the dump to the deadline.
#[test]
fn cache_dump_enrichment_is_bounded_by_count_and_its_own_budget() {
    run(async {
        let big = ["--scenario", "tree", "--nodes", "600", "--fanout", "3"];
        let Some(r) = rig(&big).await else { return };
        let b = strategy::cache_dump(&r.cx, 1000, dl()).await.unwrap();
        assert_eq!(b.nodes.len(), 600);
        let enriched = b
            .nodes
            .iter()
            .filter(|(_, n)| n.have.contains(PropMask::ACCESSIBLE_ID))
            .count();
        assert!(
            enriched <= 512,
            "the documented cap bounds the lookup count: {enriched}"
        );
        assert!(
            b.nodes.iter().skip(512).all(
                |(_, n)| n.accessible_id.is_none() && !n.have.contains(PropMask::ACCESSIBLE_ID)
            ),
            "items after the 512th are never enriched"
        );

        let Some(mut r) = rig(&big).await else { return };
        r.app
            .cmd(r#""cmd":"hang","mode":"delay","ms":100,"methods":["Get:AccessibleId"]"#)
            .expect("configure the delay");
        let t = std::time::Instant::now();
        let b = strategy::cache_dump(&r.cx, 1000, dl()).await.unwrap();
        let took = t.elapsed();
        assert_eq!(b.nodes.len(), 600);
        assert!(
            took < Duration::from_millis(600),
            "dump stalled on a hanging property: {took:?}"
        );
        assert!(
            b.nodes
                .iter()
                .all(|(_, n)| !n.have.contains(PropMask::ACCESSIBLE_ID)),
            "lookups past the enrichment budget leave items without an id"
        );
    });
}
