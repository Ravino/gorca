// SPDX-License-Identifier: GPL-3.0-or-later
//! Connector behavior over the in-process ChannelSource (no D-Bus, no socket, no live session).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::single_range_in_vec_init,
    clippy::cast_possible_truncation,
    clippy::assertions_on_constants,
    clippy::manual_let_else,
    clippy::collapsible_if,
    clippy::items_after_statements
)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use gorca_connector_accesskit::{ActionFrame, ChannelFrame, Close, Hello, PeerIdentity};
use gorca_connector_api::{
    ActionReq, BackendError, BackendOp, BackendReply, BackendRequest, LocateAim, MatchRule,
};
use gorca_ingress::IngressConfig;
use gorca_model::{
    AppId, AppLifecycle, ChildList, ConnectorKind, LocalId, NodeEvent, NodeKey, Point, PropMask,
    Role, TextGranularity, TextQuery, Value, WebEngine, is_secret_node,
};
use gorca_sem_accesskit::{
    NodeId, NodeUpdate, TextData, TextLine, TreeId, TreeInfo, TreeUpdate, ValueData, WindowInfo,
};
use gorca_testkit::conformance::{c1_push_cost, c2_all_within_deadline, c2_requests_are_answered};

/// The workflow sets this on shared CI runners, where the 100 ms wall-clock apply budget for a
/// 20,001-node update can be exceeded by runner load alone.
fn slow_ci() -> bool {
    matches!(std::env::var("GORCA_CI_SKIP_SLOW"), Ok(v) if !v.is_empty() && v != "0")
}

fn skip_slow_ci(test: &str) {
    use std::io::Write as _;
    let line = format!("SKIP: slow CI runner cannot run timing-sensitive test {test}\n");
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/stderr") {
        let _ = f.write_all(line.as_bytes());
    } else {
        eprintln!("{line}");
    }
}

fn node(id: u64, role: &str) -> NodeUpdate {
    NodeUpdate::new(NodeId(id), role)
}

fn tree_info(id: u64, root: u64, full: bool) -> TreeInfo {
    TreeInfo {
        id: TreeId(id),
        root: NodeId(root),
        app_name: Some("Demo".into()),
        toolkit: Some("gtk4".into()),
        window: None,
        scale: Some(1.0),
        full,
    }
}

fn full_update(id: u64, root: u64, nodes: Vec<NodeUpdate>) -> TreeUpdate {
    TreeUpdate::new(Some(tree_info(id, root, true)), nodes)
}

fn sample_update() -> TreeUpdate {
    let mut root = node(1, "window");
    root.label = Some("Demo".into());
    root.children = vec![NodeId(2), NodeId(3)];
    root.bounds = Some(gorca_sem_accesskit::RectF {
        x: 0.0,
        y: 0.0,
        w: 400.0,
        h: 300.0,
    });
    let mut button = node(2, "button");
    button.label = Some("Close".into());
    button.states = gorca_sem_accesskit::STATE_FOCUSABLE;
    button.actions = vec!["click".into(), "focus".into()];
    button.bounds = Some(gorca_sem_accesskit::RectF {
        x: 10.0,
        y: 10.0,
        w: 80.0,
        h: 30.0,
    });
    let mut check = node(3, "check_box");
    check.label = Some("Enable".into());
    check.states = gorca_sem_accesskit::STATE_FOCUSABLE | gorca_sem_accesskit::STATE_TOGGLED;
    check.props.toggled = Some(gorca_sem_accesskit::Toggled::On);
    check.bounds = Some(gorca_sem_accesskit::RectF {
        x: 100.0,
        y: 10.0,
        w: 80.0,
        h: 30.0,
    });
    let mut update = full_update(1, 1, vec![root, button, check]);
    update.focus = Some(NodeId(2));
    update
}

fn fetch(node: NodeKey) -> BackendOp {
    BackendOp::Fetch {
        node,
        want: PropMask::ALL,
    }
}

#[tokio::test]
async fn hello_announces_complete_app_info_and_update_pushes_snapshots_and_events() {
    let h = Harness::channel().await;
    let mut p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let (info, _seen) = h.wait_appeared(app, Duration::from_secs(2)).await;
    assert_eq!(info.toolkit.as_ref(), "gtk4");
    assert_eq!(info.app_name.as_ref(), "Demo");
    assert_eq!(info.pid, Some(4242));
    assert_eq!(info.connector_kind, ConnectorKind::AccessKit);
    assert!(info.same_uid);
    assert_eq!(info.exe.as_deref(), Some("demo"));
    assert!(matches!(
        info.evidence.as_ref(),
        gorca_model::IdentityEvidence::Exe { .. }
    ));
    assert!(!info.verified_shell);
    assert!(!info.dump_complete);
    assert_eq!(info.web_engine, WebEngine::None);
    assert_eq!(info.text_unit, gorca_model::TextUnit::Scalar);
    assert_eq!(
        info.root,
        Some(NodeKey {
            app,
            local: LocalId(0)
        })
    );
    assert_eq!(info.sem_tables.map(|t| t.name), Some("accesskit"));
    // Ready follows.
    let start = Instant::now();
    loop {
        if h.lifecycle(app)
            .iter()
            .any(|l| matches!(l, AppLifecycle::Ready))
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The registrar saw a placeholder-root announce; the core applies the Appeared info.
    assert_eq!(
        h.apps.lock().unwrap().get(&app).unwrap().initial_info.root,
        None
    );

    p.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    let events = h
        .wait_events(app, Duration::from_secs(2), |evs| {
            evs.iter()
                .any(|e| matches!(e, NodeEvent::FocusChanged { .. }))
        })
        .await;
    let app_root = NodeKey {
        app,
        local: LocalId(0),
    };
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::ChildrenChanged { node } if *node == app_root)),
        "{events:?}"
    );
    let focus = events
        .iter()
        .find_map(|e| match e {
            NodeEvent::FocusChanged { node } => Some(*node),
            _ => None,
        })
        .unwrap();
    assert_eq!(focus.app, app);
    assert_ne!(focus.local, LocalId(0));

    let snaps = h
        .wait_snapshots(app, Duration::from_secs(2), |ss| ss.len() >= 4)
        .await;
    let root_key = NodeKey {
        app,
        local: LocalId(1),
    };
    assert!(snaps.iter().any(|s| s.key() == app_root));
    let root_snap = snaps.iter().find(|s| s.key() == root_key).unwrap();
    assert_eq!(root_snap.role_log_name(), "window");
    assert_eq!(root_snap.name().as_deref(), Some("Demo"));
    assert_eq!(root_snap.parent(), Some(app_root));
    match root_snap.children() {
        ChildList::Known(c) => assert_eq!(c.len(), 2),
        other => panic!("children: {other:?}"),
    }

    // Every local node resolves through Fetch; the app root path is the synthetic root.
    let reply = h.request(app, fetch(app_root), 200).await.unwrap();
    let BackendReply::Node(snap) = reply else {
        panic!("root fetch");
    };
    assert_eq!(snap.key(), app_root);
    assert_eq!(snap.role_log_name(), "application");
    let BackendReply::Children(children) = h
        .request(
            app,
            BackendOp::Children {
                node: app_root,
                range: 0..10,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("children");
    };
    assert_eq!(children, vec![root_key]);
    let BackendReply::Children(kids) = h
        .request(
            app,
            BackendOp::Children {
                node: root_key,
                range: 0..10,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("children root");
    };
    assert_eq!(kids.len(), 2);
    // Fetch a child snapshot and check mapped states / role.
    let button = kids[0];
    let BackendReply::Node(bs) = h.request(app, fetch(button), 200).await.unwrap() else {
        panic!("button fetch");
    };
    assert_eq!(bs.role_log_name(), "button");
    assert_eq!(bs.name().as_deref(), Some("Close"));
    let check = kids[1];
    let BackendReply::Node(cs) = h.request(app, fetch(check), 200).await.unwrap() else {
        panic!("check fetch");
    };
    assert_eq!(cs.role_log_name(), "check_box");
    let entry = cs.sem().rec.as_ref().expect("record");
    assert!(!entry.sem.flags.contains(gorca_model::sem::SemFlags::SECRET));
    // Unknown node key is Gone.
    let gone = h
        .request(
            app,
            fetch(NodeKey {
                app,
                local: LocalId(9999),
            }),
            200,
        )
        .await;
    assert!(matches!(gone, Err(BackendError::Gone)));

    // Action frame reaches the producer and is answered ActionDone at send.
    let before = h.state.counters().actions_sent;
    let reply = h
        .request(
            app,
            BackendOp::Action(ActionReq::Click { node: button }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(reply, BackendReply::ActionDone));
    let action = tokio::time::timeout(Duration::from_secs(2), p.recv_action())
        .await
        .expect("action within deadline")
        .expect("action");
    assert_eq!(
        action,
        ActionFrame {
            tree: 1,
            node: 2,
            action: "click".into(),
            text: None,
            range: None,
        }
    );
    assert_eq!(h.state.counters().actions_sent, before + 1);
    // Click on a node without the action is NotSupported.
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::Click { node: check }),
            200,
        )
        .await;
    assert!(matches!(r, Err(BackendError::NotSupported)));
    // SetValue carries text; SetCaret carries a collapsed range.
    let mut value_node = node(4, "text_input");
    value_node.actions = vec!["set_value".into(), "set_text_selection".into()];
    value_node.text = Some(TextData {
        value: "Ada".into(),
        word_starts: Some(vec![0]),
        caret: Some(1),
        selections: vec![],
        lines: None,
    });
    let mut root_update = sample_update();
    root_update.nodes[0].children.push(NodeId(4));
    root_update.nodes.push(value_node);
    p.send(ChannelFrame::Update(Box::new(root_update)))
        .await
        .unwrap();
    let value_key = NodeKey {
        app,
        local: LocalId(4),
    };
    // Ensure the node is live before the action.
    let start = Instant::now();
    loop {
        if matches!(
            h.request(app, fetch(value_key), 100).await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::SetValue {
                node: value_key,
                value: Value::Text("Grace".into()),
            }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::ActionDone));
    let a = tokio::time::timeout(Duration::from_secs(2), p.recv_action())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.action, "set_value");
    assert_eq!(a.text.as_deref(), Some("Grace"));
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::SetCaret {
                node: value_key,
                offset: 99,
            }),
            200,
        )
        .await
        .unwrap();
    assert!(matches!(r, BackendReply::ActionDone));
    let a = tokio::time::timeout(Duration::from_secs(2), p.recv_action())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.action, "set_text_selection");
    assert_eq!(a.range, Some((3, 3)), "clamped to scalar length");

    // Close retires the app scope.
    p.send(ChannelFrame::Close(Close { reason: None }))
        .await
        .unwrap();
    h.wait_gone(app, Duration::from_secs(2)).await;
    let lifecycle = h.lifecycle(app);
    assert!(
        lifecycle.iter().any(|l| matches!(l, AppLifecycle::Gone)),
        "{lifecycle:?}"
    );
    // A request on the retired scope is Gone or timeout (never blocks).
    let after = h.request_tx(app).try_send(BackendRequest {
        id: h.next_id(),
        deadline: gorca_rt::Deadline::after(&gorca_rt::Clock::System, Duration::from_millis(50)),
        class: gorca_rt::BudgetClass::Interactive,
        op: BackendOp::Probe,
        reply: {
            let (tx, _rx) = gorca_rt::oneshot::channel();
            tx
        },
    });
    assert!(after.is_err(), "retired app's core half is closed");
    assert_eq!(
        h.state
            .close_reason_count(gorca_connector_accesskit::CloseReason::PeerClose),
        1
    );
    h.stop().await;
}

#[tokio::test]
async fn subtree_children_siblings_ancestry_cache_dump_collection_and_hittest() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    let mut update = sample_update();
    update.tree.as_mut().unwrap().window = Some(WindowInfo {
        title: "Demo window".into(),
        origin: (100.0, 50.0),
        size: (400.0, 300.0),
        active: true,
    });
    p.send(ChannelFrame::Update(Box::new(update)))
        .await
        .unwrap();
    let app_root = NodeKey {
        app,
        local: LocalId(0),
    };
    let root = NodeKey {
        app,
        local: LocalId(1),
    };
    // Wait until the tree is applied.
    let start = Instant::now();
    loop {
        if matches!(
            h.request(app, fetch(root), 100).await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let children = match h
        .request(
            app,
            BackendOp::Children {
                node: root,
                range: 0..10,
            },
            200,
        )
        .await
        .unwrap()
    {
        BackendReply::Children(c) => c,
        other => panic!("{other:?}"),
    };
    let button = children[0];
    let check = children[1];

    let BackendReply::Subtree(batch) = h
        .request(
            app,
            BackendOp::Subtree {
                root,
                max_nodes: 10,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("subtree");
    };
    assert_eq!(batch.nodes.len(), 3);
    assert!(!batch.truncated);
    let BackendReply::Subtree(partial) = h
        .request(app, BackendOp::Subtree { root, max_nodes: 1 }, 200)
        .await
        .unwrap()
    else {
        panic!("partial");
    };
    assert_eq!(partial.nodes.len(), 1);
    assert!(partial.truncated);

    let BackendReply::Subtree(cs) = h
        .request(
            app,
            BackendOp::ChildSnapshots {
                node: root,
                range: 0..1,
                want: PropMask::NAME,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("child snapshots");
    };
    assert_eq!(cs.nodes.len(), 1);
    assert_eq!(cs.nodes[0].key(), button);

    let BackendReply::Subtree(sib) = h
        .request(
            app,
            BackendOp::Siblings {
                parent: root,
                node: check,
                before: 1,
                after: 0,
                indexed: false,
                want: PropMask::NAME,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("siblings");
    };
    assert_eq!(sib.nodes.len(), 2);
    assert_eq!(sib.nodes[0].key(), button);
    assert_eq!(sib.nodes[1].key(), check);
    // A non-child yields an empty batch.
    let BackendReply::Subtree(empty) = h
        .request(
            app,
            BackendOp::Siblings {
                parent: root,
                node: root,
                before: 1,
                after: 1,
                indexed: false,
                want: PropMask::NAME,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("siblings empty");
    };
    assert!(empty.nodes.is_empty());

    let BackendReply::Subtree(anc) = h
        .request(
            app,
            BackendOp::Ancestry {
                node: button,
                max_depth: 8,
                want: PropMask::ALL,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("ancestry");
    };
    let keys: Vec<_> = anc.nodes.iter().map(|s| s.key()).collect();
    assert_eq!(keys, vec![button, root, app_root]);
    assert!(!anc.truncated);

    let BackendReply::Subtree(dump) = h
        .request(app, BackendOp::CacheDump { max_nodes: 100 }, 200)
        .await
        .unwrap()
    else {
        panic!("cache dump");
    };
    assert_eq!(dump.nodes.len(), 4);
    assert!(!dump.truncated);
    let BackendReply::Subtree(trunc) = h
        .request(app, BackendOp::CacheDump { max_nodes: 2 }, 200)
        .await
        .unwrap()
    else {
        panic!("cache dump trunc");
    };
    assert_eq!(trunc.nodes.len(), 2);
    assert!(trunc.truncated);

    let BackendReply::Matches(m) = h
        .request(
            app,
            BackendOp::Collection(MatchRule {
                root: app_root,
                roles: vec![Role::CheckBox],
                states_all: gorca_model::StateSet::CHECKED,
                states_none: gorca_model::StateSet::empty(),
                max_results: 10,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("matches");
    };
    assert_eq!(m, vec![check]);

    let BackendReply::Hit(hit) = h
        .request(
            app,
            BackendOp::HitTest {
                root,
                point: Point { x: 20, y: 20 },
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("hit");
    };
    assert_eq!(hit, Some(button));
    let BackendReply::Hit(hit_empty) = h
        .request(
            app,
            BackendOp::HitTest {
                root,
                point: Point { x: 390, y: 290 },
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("hit empty");
    };
    assert_eq!(hit_empty, Some(root));

    // Locate: centre, At, Outside, strict refusal, and offset without lines refusal.
    let BackendReply::Target(gorca_output_api::PointTarget::Window { top, x, y }) = h
        .request(
            app,
            BackendOp::Locate {
                node: button,
                offset: None,
                strict: false,
                aim: LocateAim::Centre,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("locate");
    };
    assert_eq!(top.pid, 4242);
    assert_eq!(top.title.as_ref(), "Demo window");
    assert_eq!(top.atspi_origin, (100, 50));
    assert_eq!(top.atspi_size, (400, 300));
    assert!(top.active);
    assert_eq!((x, y), (50.0, 25.0));
    let BackendReply::Target(gorca_output_api::PointTarget::Window { x, y, .. }) = h
        .request(
            app,
            BackendOp::Locate {
                node: button,
                offset: None,
                strict: false,
                aim: LocateAim::At { x: 0, y: 0 },
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("locate at");
    };
    assert_eq!((x, y), (10.0, 10.0));
    let BackendReply::Target(gorca_output_api::PointTarget::Window { x, y, .. }) = h
        .request(
            app,
            BackendOp::Locate {
                node: root,
                offset: None,
                strict: false,
                aim: LocateAim::Outside { node: button },
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!("locate outside");
    };
    assert!(
        !(x > 10.0 && x < 90.0 && y > 10.0 && y < 40.0),
        "outside: {x},{y}"
    );
    let strict = h
        .request(
            app,
            BackendOp::Locate {
                node: button,
                offset: None,
                strict: true,
                aim: LocateAim::Centre,
            },
            200,
        )
        .await;
    assert!(matches!(
        strict,
        Err(BackendError::Protocol(msg)) if msg == "covered"
    ));
    let no_lines = h
        .request(
            app,
            BackendOp::Locate {
                node: button,
                offset: Some(0),
                strict: false,
                aim: LocateAim::Centre,
            },
            200,
        )
        .await;
    assert!(matches!(no_lines, Err(BackendError::NotSupported)));
    h.stop().await;
}

#[tokio::test]
async fn text_queries_mapping_clamping_password_and_debug_redaction() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    let mut root = node(1, "window");
    root.children = vec![NodeId(2), NodeId(3)];
    let mut text = node(2, "paragraph");
    text.label = Some("Paragraph".into());
    text.text = Some(TextData {
        value: "Hi 😀 world\nnext".into(),
        word_starts: Some(vec![0, 3, 5, 11]),
        caret: Some(4),
        selections: vec![0..2],
        lines: Some(vec![
            TextLine {
                range: 0..10,
                text: "Hi 😀 world".into(),
                bounds: Some(gorca_sem_accesskit::RectF {
                    x: 0.0,
                    y: 0.0,
                    w: 100.0,
                    h: 20.0,
                }),
            },
            TextLine {
                range: 11..15,
                text: "next".into(),
                bounds: Some(gorca_sem_accesskit::RectF {
                    x: 0.0,
                    y: 20.0,
                    w: 60.0,
                    h: 20.0,
                }),
            },
        ]),
    });
    let mut pass = node(3, "password_input");
    pass.label = Some("Password".into());
    pass.value = Some(ValueData::Text("hunter2".into()));
    pass.text = Some(TextData {
        value: "hunter2".into(),
        word_starts: None,
        caret: Some(7),
        selections: vec![],
        lines: None,
    });
    let mut update = TreeUpdate::new(
        Some(TreeInfo {
            id: TreeId(1),
            root: NodeId(1),
            app_name: Some("Demo".into()),
            toolkit: Some("gtk4".into()),
            window: Some(WindowInfo {
                title: "W".into(),
                origin: (0.0, 0.0),
                size: (400.0, 300.0),
                active: true,
            }),
            scale: Some(1.0),
            full: true,
        }),
        vec![root, text, pass],
    );
    update.focus = Some(NodeId(2));
    p.send(ChannelFrame::Update(Box::new(update)))
        .await
        .unwrap();
    let root_key = NodeKey {
        app,
        local: LocalId(1),
    };
    let start = Instant::now();
    loop {
        if matches!(
            h.request(app, fetch(root_key), 100).await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let children = match h
        .request(
            app,
            BackendOp::Children {
                node: root_key,
                range: 0..10,
            },
            200,
        )
        .await
        .unwrap()
    {
        BackendReply::Children(c) => c,
        _ => panic!("children"),
    };
    let para_key = children[0];
    let pass_key = children[1];
    // GetText clamps to scalar offsets; astral char counts as one scalar.
    let BackendReply::Text(s) = h
        .request(
            app,
            BackendOp::Text(TextQuery::GetText {
                node: para_key,
                range: 0..6,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("text");
    };
    assert_eq!(s.as_ref(), "Hi 😀 w");
    let BackendReply::Text(clamped) = h
        .request(
            app,
            BackendOp::Text(TextQuery::GetText {
                node: para_key,
                range: 100..200,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("clamp");
    };
    assert_eq!(clamped.as_ref(), "");
    let BackendReply::CaretOffset(caret) = h
        .request(
            app,
            BackendOp::Text(TextQuery::CaretOffset { node: para_key }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("caret");
    };
    assert_eq!(caret, 4);
    let BackendReply::Window(w) = h
        .request(
            app,
            BackendOp::Text(TextQuery::Window {
                node: para_key,
                around: None,
                radius: 2,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("window");
    };
    assert_eq!(w.base, 2);
    assert_eq!(w.len, 15);
    assert_eq!(w.caret, Some(4));
    let BackendReply::Window(screen) = h
        .request(
            app,
            BackendOp::Text(TextQuery::Screen { node: para_key }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("screen");
    };
    assert_eq!(screen.base, 0);
    assert_eq!(screen.text.as_ref(), "Hi 😀 world\nnext");
    assert_eq!(screen.caret, Some(4));
    let BackendReply::Unit(u) = h
        .request(
            app,
            BackendOp::Text(TextQuery::AtOffset {
                node: para_key,
                offset: 9,
                unit: TextGranularity::Word,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("unit");
    };
    assert_eq!(u.range, 5..10);
    assert_eq!(u.text.as_ref(), "world");
    let BackendReply::Unit(line) = h
        .request(
            app,
            BackendOp::Text(TextQuery::AtOffset {
                node: para_key,
                offset: 12,
                unit: TextGranularity::Line,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("line unit");
    };
    assert_eq!(line.range, 11..15);
    assert_eq!(line.text.as_ref(), "next");
    let BackendReply::Unit(par) = h
        .request(
            app,
            BackendOp::Text(TextQuery::AtOffset {
                node: para_key,
                offset: 1,
                unit: TextGranularity::Paragraph,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("paragraph");
    };
    assert_eq!(par.range, 0..10);
    let sentence = h
        .request(
            app,
            BackendOp::Text(TextQuery::AtOffset {
                node: para_key,
                offset: 0,
                unit: TextGranularity::Sentence,
            }),
            200,
        )
        .await;
    assert!(matches!(sentence, Err(BackendError::NotSupported)));
    let BackendReply::Selections(sels) = h
        .request(
            app,
            BackendOp::Text(TextQuery::Selections { node: para_key }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("selections");
    };
    assert_eq!(sels.ranges.len(), 1);
    assert_eq!(sels.ranges[0].0, 0..2);
    assert_eq!(sels.ranges[0].1.as_ref(), "Hi");
    let BackendReply::Lines(lines) = h
        .request(
            app,
            BackendOp::Text(TextQuery::VisibleLines {
                node: para_key,
                clip: gorca_model::Rect {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 20,
                },
                max_lines: 10,
                max_bytes: 1000,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("visible lines");
    };
    assert_eq!(lines.lines.len(), 1);
    assert_eq!(lines.lines[0].text.as_ref(), "Hi 😀 world");
    assert!(matches!(
        h.request(
            app,
            BackendOp::Text(TextQuery::Format {
                node: para_key,
                offset: 0,
            }),
            200,
        )
        .await,
        Err(BackendError::NotSupported)
    ));

    // Password: secret mark reaches the snapshot; value and text stay available to the core,
    // but Debug never prints them.
    let BackendReply::Node(ps) = h.request(app, fetch(pass_key), 200).await.unwrap() else {
        panic!("password");
    };
    assert_eq!(ps.role_log_name(), "password_entry");
    assert!(ps.native_password());
    assert!(is_secret_node(&ps));
    assert_eq!(ps.value(), &Some(Value::Text(Arc::from("hunter2"))));
    // Connector diagnostics are counts/reasons only; counters never carry node text.
    let counters_dbg = format!("{:?}", h.state.counters());
    assert!(!counters_dbg.contains("hunter2"), "{counters_dbg}");
    // Password text is carried for the core's secret path.
    let BackendReply::Text(pw) = h
        .request(
            app,
            BackendOp::Text(TextQuery::GetText {
                node: pass_key,
                range: 0..7,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!("password text");
    };
    assert_eq!(pw.as_ref(), "hunter2");
    // Unknown raw role maps to Role::Unknown + raw note.
    let mut weird = node(4, "definitely_not_a_role");
    weird.label = Some("X".into());
    let mut root_with_weird = node(1, "window");
    root_with_weird.children = vec![NodeId(2), NodeId(3), NodeId(4)];
    p.send(ChannelFrame::Update(Box::new(TreeUpdate {
        tree: None,
        nodes: vec![root_with_weird, weird],
        focus: None,
        removed: vec![],
    })))
    .await
    .unwrap();
    let start = Instant::now();
    let weird_key = loop {
        let kids = match h
            .request(
                app,
                BackendOp::Children {
                    node: root_key,
                    range: 0..10,
                },
                200,
            )
            .await
            .unwrap()
        {
            BackendReply::Children(c) => c,
            _ => panic!(),
        };
        if let Some(k) = kids.get(2) {
            break *k;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let BackendReply::Node(ws) = h.request(app, fetch(weird_key), 200).await.unwrap() else {
        panic!("weird");
    };
    assert_eq!(ws.role_log_name(), "unknown");
    h.stop().await;
}

#[tokio::test]
async fn malformed_updates_are_counted_resync_after_full_and_close_after_three() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    // Unknown child violation (V-3).
    let mut bad_root = node(1, "window");
    bad_root.children = vec![NodeId(2)];
    let bad = TreeUpdate::new(Some(tree_info(1, 1, true)), vec![bad_root]);
    p.send(ChannelFrame::Update(Box::new(bad.clone())))
        .await
        .unwrap();
    // The next incremental is dropped while needs_resync; no close yet.
    let mut inc = node(1, "window");
    inc.label = Some("Dropped".into());
    p.send(ChannelFrame::Update(Box::new(TreeUpdate {
        tree: None,
        nodes: vec![inc],
        focus: None,
        removed: vec![],
    })))
    .await
    .unwrap();
    p.send(ChannelFrame::Update(Box::new(bad.clone())))
        .await
        .unwrap();
    let start = Instant::now();
    loop {
        let c = h.state.counters();
        if c.updates_invalid >= 2 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // A valid full update resyncs; the session stays alive.
    p.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    let app_root = NodeKey {
        app,
        local: LocalId(0),
    };
    let start = Instant::now();
    loop {
        if matches!(
            h.request(
                app,
                BackendOp::Children {
                    node: app_root,
                    range: 0..10,
                },
                100,
            )
            .await,
            Ok(BackendReply::Children(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let before = h.state.counters();
    assert!(before.updates_invalid >= 2);
    assert!(before.updates_dropped_stale >= 1);
    // Three consecutive invalid frames close the session and retire the app.
    for _ in 0..3 {
        p.send(ChannelFrame::Update(Box::new(bad.clone())))
            .await
            .unwrap();
    }
    h.wait_gone(app, Duration::from_secs(2)).await;
    let after = h.state.counters();
    assert!(after.updates_invalid >= 5);
    assert_eq!(
        after
            .close_counts
            .get("invalid_updates")
            .copied()
            .unwrap_or(0),
        1
    );
    h.stop().await;
}

#[tokio::test]
async fn multiple_trees_full_replacement_and_session_close_retirement() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    p.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    // Second tree (second window) with distinct root.
    let mut root2 = node(10, "window");
    root2.label = Some("Second".into());
    root2.children = vec![NodeId(11)];
    let mut child2 = node(11, "button");
    child2.label = Some("OK".into());
    let mut second = full_update(2, 10, vec![root2, child2]);
    second.tree.as_mut().unwrap().window = Some(WindowInfo {
        title: "Second".into(),
        origin: (0.0, 0.0),
        size: (100.0, 100.0),
        active: false,
    });
    p.send(ChannelFrame::Update(Box::new(second)))
        .await
        .unwrap();
    let app_root = NodeKey {
        app,
        local: LocalId(0),
    };
    let start = Instant::now();
    let roots = loop {
        if let BackendReply::Children(c) = h
            .request(
                app,
                BackendOp::Children {
                    node: app_root,
                    range: 0..10,
                },
                100,
            )
            .await
            .unwrap_or(BackendReply::Children(vec![]))
            && c.len() == 2
        {
            break c;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(roots.len(), 2);
    // Both trees answer their own subtrees.
    let BackendReply::Subtree(b1) = h
        .request(
            app,
            BackendOp::Subtree {
                root: roots[0],
                max_nodes: 10,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!();
    };
    let BackendReply::Subtree(b2) = h
        .request(
            app,
            BackendOp::Subtree {
                root: roots[1],
                max_nodes: 10,
            },
            200,
        )
        .await
        .unwrap()
    else {
        panic!();
    };
    assert_eq!(b1.nodes.len(), 3);
    assert_eq!(b2.nodes.len(), 2);
    // Full replacement of tree 1 removes its unreachable old children (tombstoned).
    let mut root_only = node(1, "window");
    root_only.label = Some("Only".into());
    p.send(ChannelFrame::Update(Box::new(full_update(
        1,
        1,
        vec![root_only],
    ))))
    .await
    .unwrap();
    let events = h
        .wait_events(app, Duration::from_secs(2), |evs| {
            evs.iter()
                .filter(|e| matches!(e, NodeEvent::NodeRemoved { .. }))
                .count()
                >= 2
        })
        .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::NodeRemoved { .. }))
    );
    // Session close tombstones both trees and retires the scope.
    p.send(ChannelFrame::Close(Close {
        reason: Some("bye".into()),
    }))
    .await
    .unwrap();
    h.wait_gone(app, Duration::from_secs(2)).await;
    let events = h.events(app);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::NodeRemoved { .. }))
    );
    h.stop().await;
}

#[tokio::test]
async fn reconnect_creates_a_new_app_id_and_disconnect_retires_the_old_one() {
    let h = Harness::channel().await;
    let p1 = h.connect(verified_peer()).await;
    let app1 = hello(&h, &p1, "First", "gtk4").await;
    let _ = h.wait_appeared(app1, Duration::from_secs(2)).await;
    // Drop without Close: EOF while the channel sender closes.
    drop(p1);
    h.wait_gone(app1, Duration::from_secs(2)).await;
    assert_eq!(
        h.state
            .counters()
            .close_counts
            .get("eof")
            .copied()
            .unwrap_or(0),
        1
    );
    let p2 = h.connect(verified_peer()).await;
    p2.send(ChannelFrame::Hello(Hello::new(
        Some("Second"),
        Some("gtk4"),
    )))
    .await
    .unwrap();
    let start = Instant::now();
    let app2 = loop {
        let ids = h.app_ids();
        if let Some(a) = ids.first() {
            if *a != app1 {
                break *a;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_ne!(app2.serial, app1.serial);
    assert_eq!(app2.connector, app1.connector);
    h.stop().await;
}

#[tokio::test]
async fn session_isolation_panic_free_and_c2_deadlines_hold_for_hung_producer() {
    let h = Harness::channel().await;
    let good = h.connect(verified_peer()).await;
    let app_good = hello(&h, &good, "Good", "gtk4").await;
    let _ = h.wait_appeared(app_good, Duration::from_secs(2)).await;
    good.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    // A second producer sends malformed frames and closes, while the first keeps answering.
    let bad = h.connect(PeerIdentity::verified_process(5555, 7)).await;
    bad.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    // Update before Hello is buffered; send Hello now so it becomes a second app.
    bad.send(ChannelFrame::Hello(Hello::new(Some("Bad"), Some("gtk4"))))
        .await
        .unwrap();
    let ids = h.wait_app_count(2, Duration::from_secs(2)).await;
    let app_bad = *ids.iter().find(|a| **a != app_good).unwrap();
    let _ = h.wait_appeared(app_bad, Duration::from_secs(2)).await;
    for _ in 0..3 {
        // Invalid V-3 frame on the bad session.
        let mut r = node(1, "window");
        r.children = vec![NodeId(99)];
        bad.send(ChannelFrame::Update(Box::new(TreeUpdate::new(
            Some(tree_info(9, 1, true)),
            vec![r],
        ))))
        .await
        .unwrap();
    }
    h.wait_gone(app_bad, Duration::from_secs(2)).await;
    // The good producer is unaffected and still answers Probe and Fetch.
    let probe = h.request(app_good, BackendOp::Probe, 200).await;
    assert!(matches!(probe, Ok(BackendReply::ActionDone)));
    let app_root = NodeKey {
        app: app_good,
        local: LocalId(0),
    };
    let fetch_op = fetch(app_root);
    let out = c2_requests_are_answered(&h.request_tx(app_good), || fetch_op.clone(), 20, 100).await;
    assert!(out.iter().all(|o| o.result.is_ok()));
    assert!(c2_all_within_deadline(
        &out,
        100,
        Duration::from_millis(200)
    ));
    // Requests against a producer that never sends updates are answered locally at once.
    // A different producer process: identity dedupe would otherwise fold it into the first app.
    let silent = h.connect(PeerIdentity::verified_process(5556, 8)).await;
    silent
        .send(ChannelFrame::Hello(Hello::new(
            Some("Silent"),
            Some("gtk4"),
        )))
        .await
        .unwrap();
    let ids = h.wait_app_count(2, Duration::from_secs(2)).await;
    let app_silent = *ids.iter().find(|a| **a != app_good).unwrap();
    let _ = h.wait_appeared(app_silent, Duration::from_secs(2)).await;
    let t = Instant::now();
    let r = h
        .request(
            app_silent,
            fetch(NodeKey {
                app: app_silent,
                local: LocalId(0),
            }),
            100,
        )
        .await;
    assert!(matches!(r, Ok(BackendReply::Node(_))));
    assert!(t.elapsed() < Duration::from_millis(100));
    assert_eq!(h.state.counters().session_panics, 0);
    h.stop().await;
}

#[tokio::test]
async fn preemption_reattaches_with_a_new_app_id_and_resyncs_the_tree() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let old = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(old, Duration::from_secs(2)).await;
    p.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    let _ = h
        .wait_snapshots(old, Duration::from_secs(2), |s| {
            s.iter().any(|n| n.key().local == LocalId(0))
                && s.iter().any(|n| n.key().local != LocalId(0))
        })
        .await;
    // The core retires/closes the old owner (preemption). The session keeps the tree in memory
    // and re-announces; the core assigns a fresh AppId and receives full resync snapshots.
    h.retire_from_core(old).await;
    let new = h.wait_app_except(old, Duration::from_secs(2)).await;
    assert_ne!(new, old);
    let _ = h.wait_appeared(new, Duration::from_secs(2)).await;
    let snaps = h
        .wait_snapshots(new, Duration::from_secs(2), |s| {
            s.iter().any(|n| n.key().local == LocalId(0))
                && s.iter().any(|n| n.key().local != LocalId(0))
        })
        .await;
    assert!(snaps.iter().all(|n| n.key().app == new), "{snaps:?}");
    assert!(h.contains_app(new));
    // The producer connection is still open; a later close retires the new owner cleanly.
    p.send(ChannelFrame::Close(Close::default())).await.unwrap();
    h.wait_gone(new, Duration::from_secs(2)).await;
    h.stop().await;
}

#[tokio::test]
async fn conformance_c1_push_cost_and_c3_busy_throttle_and_action_backpressure() {
    // C-1: core-side push cost on an AppPort (same code path for every connector).
    let ch = gorca_connector_api::app_channel(
        AppId {
            connector: CID,
            serial: 1,
        },
        IngressConfig::default(),
    );
    let events = gorca_testkit::storm(1, ch.port.app, 1000, 20_000);
    let per = c1_push_cost(&ch.port, events);
    assert!(per < Duration::from_micros(100), "{per:?}");

    let h = Harness::channel().await;
    let mut p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    p.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    let app_root = NodeKey {
        app,
        local: LocalId(0),
    };
    let start = Instant::now();
    loop {
        if matches!(
            h.request(app, fetch(app_root), 100).await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // C-3: fill the bounded request queue without yielding; the next request is Busy.
    let tx = h.request_tx(app);
    let mut held = Vec::new();
    for i in 0..32u64 {
        let (reply, _rx) = gorca_rt::oneshot::channel();
        let req = BackendRequest {
            id: h.next_id(),
            deadline: gorca_rt::Deadline::after(
                &gorca_rt::Clock::System,
                Duration::from_millis(500),
            ),
            class: gorca_rt::BudgetClass::Interactive,
            op: fetch(app_root),
            reply,
        };
        if tx.try_send(req).is_ok() {
            held.push(i);
        }
    }
    let busy = gorca_connector_api::request(
        &tx,
        h.next_id(),
        gorca_rt::BudgetClass::Interactive,
        BackendOp::Probe,
        gorca_rt::Deadline::after(&gorca_rt::Clock::System, Duration::from_millis(100)),
    )
    .await;
    assert!(matches!(busy, Err(BackendError::Busy)));
    // Let the session drain the held requests (their receivers were dropped) and confirm the
    // queue accepts work again.
    let start = Instant::now();
    loop {
        match h.request(app, BackendOp::Probe, 100).await {
            Ok(BackendReply::ActionDone) => break,
            Err(BackendError::Busy) => {
                assert!(
                    start.elapsed() < Duration::from_secs(2),
                    "queue not drained"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            other => panic!("unexpected probe reply: {other:?}"),
        }
    }
    // Actions: a slow producer that never drains its action channel eventually gets Busy,
    // never a blocking connector.
    let button = NodeKey {
        app,
        local: LocalId(2),
    };
    let mut sent = 0;
    let mut saw_busy = false;
    for _ in 0..100 {
        match h
            .request(
                app,
                BackendOp::Action(ActionReq::Focus { node: button }),
                100,
            )
            .await
        {
            Ok(BackendReply::ActionDone) => sent += 1,
            Err(BackendError::Busy) => {
                saw_busy = true;
                break;
            }
            other => panic!("unexpected action reply: {other:?}"),
        }
    }
    assert!(sent > 0);
    assert!(
        saw_busy,
        "action channel bound did not backpressure after {sent} sends"
    );
    // Drain all queued actions so the producer finishes cleanly.
    while p.try_recv_action().is_some() {}
    // With the queue drained, actions work again.
    let r = h
        .request(
            app,
            BackendOp::Action(ActionReq::Focus { node: button }),
            100,
        )
        .await;
    assert!(matches!(r, Ok(BackendReply::ActionDone)));
    let _ = tokio::time::timeout(Duration::from_secs(2), p.recv_action())
        .await
        .expect("action");
    h.stop().await;
}

#[tokio::test]
async fn update_storm_is_applied_coalesced_and_focus_never_dropped() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Demo", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    p.send(ChannelFrame::Update(Box::new(sample_update())))
        .await
        .unwrap();
    let root_key = NodeKey {
        app,
        local: LocalId(1),
    };
    let start = Instant::now();
    loop {
        if matches!(
            h.request(app, fetch(root_key), 100).await,
            Ok(BackendReply::Node(_))
        ) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 150 rapid label changes of the same node; all updates are applied and events coalesce.
    for i in 0..150u32 {
        let mut root = node(1, "window");
        root.label = Some(format!("Demo {i}"));
        root.children = vec![NodeId(2), NodeId(3)];
        p.send(ChannelFrame::Update(Box::new(TreeUpdate {
            tree: None,
            nodes: vec![root],
            focus: None,
            removed: vec![],
        })))
        .await
        .unwrap();
    }
    let start = Instant::now();
    loop {
        let c = h.state.counters();
        if c.updates_applied >= 151 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let events = h.events(app);
    let prop_count = events
        .iter()
        .filter(|e| matches!(e, NodeEvent::PropertiesChanged { .. }))
        .count();
    assert!(prop_count > 0);
    assert!(prop_count < 151, "expected coalescing, got {prop_count}");
    let BackendReply::Node(final_snap) = h.request(app, fetch(root_key), 200).await.unwrap() else {
        panic!();
    };
    assert_eq!(final_snap.name().as_deref(), Some("Demo 149"));
    // Focus events are never dropped: each accepted change reaches the core, one at a time.
    let mut button = node(2, "button");
    let mut check = node(3, "check_box");
    let mut focus_count = 0;
    for i in 1..=10u64 {
        let mut root = node(1, "window");
        root.label = Some(format!("Demo {i}"));
        root.children = vec![NodeId(2), NodeId(3)];
        button.label = Some("Close".into());
        button.actions = vec!["click".into()];
        check.label = Some("Enable".into());
        let focus = if i % 2 == 0 { NodeId(2) } else { NodeId(3) };
        let mut u = TreeUpdate::new(None, vec![root, button.clone(), check.clone()]);
        u.focus = Some(focus);
        p.send(ChannelFrame::Update(Box::new(u))).await.unwrap();
        let evs = h
            .wait_events(app, Duration::from_secs(2), |evs| {
                evs.iter()
                    .any(|e| matches!(e, NodeEvent::FocusChanged { .. }))
            })
            .await;
        focus_count += evs
            .iter()
            .filter(|e| matches!(e, NodeEvent::FocusChanged { .. }))
            .count();
    }
    assert_eq!(focus_count, 10);
    h.stop().await;
}

#[tokio::test]
async fn snapshot_backpressure_retries_until_the_core_drains_the_control_queue() {
    if slow_ci() {
        skip_slow_ci(
            "gorca-connector-accesskit::channel::snapshot_backpressure_retries_until_the_core_drains_the_control_queue",
        );
        return;
    }
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Big", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    const COUNT: u64 = 20_001;
    let mut root = node(1, "window");
    root.label = Some("Big".into());
    root.children = (2..=COUNT).map(NodeId).collect();
    let mut nodes = Vec::with_capacity(COUNT as usize);
    nodes.push(root);
    for id in 2..=COUNT {
        let mut n = node(id, "button");
        n.label = Some("b".into());
        nodes.push(n);
    }
    p.send(ChannelFrame::Update(Box::new(full_update(1, 1, nodes))))
        .await
        .unwrap();
    // The control queue holds 64 batches (256 nodes each); the rest stay in the outbox.
    let start = Instant::now();
    loop {
        let c = h.state.counters();
        if c.updates_applied >= 1 && c.snapshot_retries >= 1 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "no retry: {:?}",
            h.state.counters()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Drain the core side; the retry timer delivers the remaining snapshots.
    let start = Instant::now();
    let mut keys = std::collections::HashSet::new();
    loop {
        for c in h.control(app) {
            if let gorca_connector_api::AppControl::Snapshot(batch) = c {
                for snap in batch.nodes {
                    keys.insert(snap.key());
                }
            }
        }
        if keys.len() > COUNT as usize {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "snapshots {}/{}, counters {:?}",
            keys.len(),
            COUNT + 1,
            h.state.counters()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let app_root = NodeKey {
        app,
        local: LocalId(0),
    };
    assert_eq!(keys.len(), COUNT as usize + 1);
    assert!(keys.contains(&app_root));
    assert!(h.state.counters().snapshot_retries >= 1);
    assert_eq!(h.state.counters().nodes_live, COUNT);
    h.stop().await;
}

#[tokio::test]
async fn text_run_churn_keeps_the_container_key_and_readd_never_revives_a_local_id() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Edit", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    let mut root = node(1, "window");
    root.label = Some("Edit".into());
    root.children = vec![NodeId(2)];
    let mut para = node(2, "paragraph");
    para.label = Some("P".into());
    para.text = Some(TextData {
        value: "Hello".into(),
        word_starts: Some(vec![0]),
        caret: Some(2),
        selections: vec![2..4],
        lines: Some(vec![TextLine {
            range: 0..5,
            text: "Hello".into(),
            bounds: None,
        }]),
    });
    let mut first = full_update(1, 1, vec![root.clone(), para.clone()]);
    first.focus = Some(NodeId(2));
    p.send(ChannelFrame::Update(Box::new(first))).await.unwrap();
    let root_key = NodeKey {
        app,
        local: LocalId(1),
    };
    let para_key = NodeKey {
        app,
        local: LocalId(2),
    };
    let start = Instant::now();
    loop {
        if let Ok(BackendReply::Node(snap)) = h.request(app, fetch(para_key), 100).await {
            assert_eq!(snap.role_log_name(), "paragraph");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Consume the initial events and wait for focus to settle.
    let initial = h
        .wait_events(app, Duration::from_secs(2), |evs| {
            evs.iter()
                .any(|e| matches!(e, NodeEvent::FocusChanged { node } if *node == para_key))
        })
        .await;
    assert!(
        initial
            .iter()
            .any(|e| matches!(e, NodeEvent::FocusChanged { .. }))
    );
    // Prepend text to the same container: local id and focus stay put, text delta is local.
    para.text.as_mut().unwrap().value = "XHello".into();
    para.text.as_mut().unwrap().caret = Some(2);
    para.text.as_mut().unwrap().word_starts = Some(vec![0]);
    p.send(ChannelFrame::Update(Box::new(TreeUpdate {
        tree: None,
        nodes: vec![para.clone()],
        focus: Some(NodeId(2)),
        removed: vec![],
    })))
    .await
    .unwrap();
    let after = h
        .wait_events(app, Duration::from_secs(2), |evs| {
            evs.iter()
                .any(|e| matches!(e, NodeEvent::TextChanged { .. }))
        })
        .await;
    assert!(
        !after
            .iter()
            .any(|e| matches!(e, NodeEvent::FocusChanged { .. })),
        "text edit must not produce a focus change: {after:?}"
    );
    let text_event = after
        .iter()
        .find_map(|e| match e {
            NodeEvent::TextChanged { node, delta } => Some((*node, delta.clone())),
            _ => None,
        })
        .expect("text diff");
    assert_eq!(text_event.0, para_key);
    let BackendReply::Text(all) = h
        .request(
            app,
            BackendOp::Text(TextQuery::GetText {
                node: para_key,
                range: 0..100,
            }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!();
    };
    assert_eq!(all.as_ref(), "XHello");
    let BackendReply::CaretOffset(caret) = h
        .request(
            app,
            BackendOp::Text(TextQuery::CaretOffset { node: para_key }),
            200,
        )
        .await
        .unwrap()
    else {
        panic!();
    };
    assert_eq!(caret, 2);
    // Remove the node, then re-add the same (tree, node) id: a fresh LocalId is assigned.
    let mut root_empty = root.clone();
    root_empty.children = vec![];
    p.send(ChannelFrame::Update(Box::new(TreeUpdate {
        tree: None,
        nodes: vec![root_empty],
        focus: None,
        removed: vec![],
    })))
    .await
    .unwrap();
    let removed_events = h
        .wait_events(app, Duration::from_secs(2), |evs| {
            evs.iter()
                .any(|e| matches!(e, NodeEvent::NodeRemoved { node } if *node == para_key))
        })
        .await;
    assert!(
        removed_events
            .iter()
            .any(|e| matches!(e, NodeEvent::NodeRemoved { node } if *node == para_key))
    );
    assert!(matches!(
        h.request(app, fetch(para_key), 200).await,
        Err(BackendError::Gone)
    ));
    let mut para2 = node(2, "paragraph");
    para2.label = Some("Again".into());
    p.send(ChannelFrame::Update(Box::new(TreeUpdate {
        tree: None,
        nodes: vec![root, para2],
        focus: Some(NodeId(2)),
        removed: vec![],
    })))
    .await
    .unwrap();
    let start = Instant::now();
    let new_para = loop {
        let kids = match h
            .request(
                app,
                BackendOp::Children {
                    node: root_key,
                    range: 0..10,
                },
                100,
            )
            .await
            .unwrap()
        {
            BackendReply::Children(c) => c,
            _ => panic!(),
        };
        if let Some(k) = kids.first() {
            break *k;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_ne!(
        new_para.local, para_key.local,
        "a readded pair gets a new LocalId"
    );
    let BackendReply::Node(snap) = h.request(app, fetch(new_para), 200).await.unwrap() else {
        panic!();
    };
    assert_eq!(snap.name().as_deref(), Some("Again"));
    h.stop().await;
}

#[tokio::test(start_paused = true)]
async fn missing_hello_closes_the_session_after_the_startup_deadline() {
    let h = Harness::channel().await;
    let _p = h.connect(verified_peer()).await;
    // Advance virtual time past the 2 s handshake deadline while the producer sends nothing.
    tokio::time::advance(Duration::from_secs(3)).await;
    let start = Instant::now();
    loop {
        let c = h.state.counters();
        if c.close_counts.get("hello_timeout").copied().unwrap_or(0) == 1 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(h.app_ids().is_empty());
    h.stop().await;
}

async fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut done: F) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < timeout,
            "condition not reached in {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn secret_live_region_announcements_are_withheld_fail_closed() {
    use gorca_sem_accesskit::{LivePoliteness, LiveProps, LiveRelevant, STATE_MODAL, ValueData};

    let live = LiveProps {
        politeness: LivePoliteness::Polite,
        atomic: false,
        relevant: LiveRelevant::default(),
        root: true,
    };
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Login", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;

    let mut root = node(1, "window");
    root.label = Some("Sign in".into());
    root.children = vec![NodeId(2), NodeId(3)];
    let mut password = node(2, "password_input");
    password.label = Some("PW-LABEL".into());
    password.value = Some(ValueData::Text("SUPERSECRET-PW-BASE".into()));
    let mut dialog = node(3, "dialog");
    dialog.label = Some("Dialog".into());
    dialog.states = STATE_MODAL;
    dialog.children = vec![NodeId(4), NodeId(5)];
    let mut inner_pw = node(4, "password_input");
    inner_pw.label = Some("Inner".into());
    inner_pw.value = Some(ValueData::Text("SUPERSECRET-PW-MODAL".into()));
    let mut status = node(5, "status");
    status.label = Some("old-status".into());
    status.props.live = Some(live);
    p.send(ChannelFrame::Update(Box::new(full_update(
        1,
        1,
        vec![root, password, dialog, inner_pw, status],
    ))))
    .await
    .unwrap();
    wait_until(Duration::from_secs(2), || {
        h.state.counters().updates_applied >= 1
    })
    .await;

    let mut pw2 = node(2, "password_input");
    pw2.label = Some("SUPERSECRET-PW-LIVE".into());
    pw2.value = Some(ValueData::Text("SUPERSECRET-PW-LIVE".into()));
    pw2.props.live = Some(live);
    let mut status2 = node(5, "status");
    status2.label = Some("SUPERSECRET-PW-STATUS".into());
    status2.props.live = Some(live);
    p.send(ChannelFrame::Update(Box::new(TreeUpdate::new(
        None,
        vec![pw2, status2],
    ))))
    .await
    .unwrap();
    wait_until(Duration::from_secs(2), || {
        h.state.counters().updates_applied >= 2
    })
    .await;
    wait_until(Duration::from_secs(2), || {
        h.state.counters().announcements_withheld >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let events = h.events(app);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, NodeEvent::Announcement { .. })),
        "secret live region announced: {events:?}"
    );
    let dbg = format!("{events:?}");
    assert!(!dbg.contains("SUPERSECRET-PW"), "{dbg}");
    assert!(!format!("{:?}", h.state.counters()).contains("SUPERSECRET-PW"));
    h.stop().await;
}

#[tokio::test]
async fn tree_info_web_engine_claim_is_refused() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Native", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    let mut root = node(1, "window");
    root.label = Some("Browser".into());
    let mut info = tree_info(1, 1, true);
    info.toolkit = Some("gecko".into());
    p.send(ChannelFrame::Update(Box::new(TreeUpdate::new(
        Some(info),
        vec![root],
    ))))
    .await
    .unwrap();
    h.wait_gone(app, Duration::from_secs(2)).await;
    assert_eq!(
        h.state
            .close_reason_count(gorca_connector_accesskit::CloseReason::WebAppRefused),
        1
    );
    assert_eq!(h.state.counters().updates_applied, 0);
    h.stop().await;
}

#[tokio::test]
async fn pre_hello_update_flood_is_bounded_and_refused() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    for _ in 0..9 {
        if p.send(ChannelFrame::Update(Box::new(sample_update())))
            .await
            .is_err()
        {
            break;
        }
    }
    wait_until(Duration::from_secs(2), || {
        h.state
            .close_reason_count(gorca_connector_accesskit::CloseReason::Overflow)
            == 1
    })
    .await;
    assert!(h.app_ids().is_empty());
    assert_eq!(h.state.counters().nodes_live, 0);
    h.stop().await;
}

#[tokio::test]
async fn concurrent_sessions_are_capped_and_refusals_counted() {
    let h = Harness::channel().await;
    let mut producers = Vec::new();
    for _ in 0..17 {
        producers.push(h.connect(verified_peer()).await);
    }
    wait_until(Duration::from_secs(2), || {
        h.state.counters().sessions_refused >= 1 && h.state.counters().active_sessions <= 16
    })
    .await;
    let c = h.state.counters();
    assert_eq!(c.sessions_refused, 1);
    assert!(c.active_sessions <= 16 && c.active_sessions >= 1);
    drop(producers);
    h.stop().await;
}

#[tokio::test]
async fn expired_and_large_requests_respect_the_request_budget() {
    let h = Harness::channel().await;
    let p = h.connect(verified_peer()).await;
    let app = hello(&h, &p, "Query", "gtk4").await;
    let _ = h.wait_appeared(app, Duration::from_secs(2)).await;
    let mut root = node(1, "window");
    root.label = Some("Root".into());
    root.children = vec![NodeId(2)];
    let mut child = node(2, "button");
    child.label = Some("One".into());
    p.send(ChannelFrame::Update(Box::new(full_update(
        1,
        1,
        vec![root, child],
    ))))
    .await
    .unwrap();
    wait_until(Duration::from_secs(2), || {
        h.state.counters().updates_applied >= 1
    })
    .await;
    let start = Instant::now();
    let expired = h
        .request(app, BackendOp::CacheDump { max_nodes: 10 }, 0)
        .await;
    assert!(matches!(expired, Err(BackendError::Timeout)), "{expired:?}");
    assert!(start.elapsed() < Duration::from_millis(100));
    let ok = h
        .request(app, BackendOp::CacheDump { max_nodes: 10 }, 200)
        .await;
    assert!(matches!(ok, Ok(BackendReply::Subtree(_))), "{ok:?}");
    h.stop().await;
}
