#![allow(clippy::unwrap_used, clippy::expect_used)]
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::reader::reader_channels;
use gorca_connector_api::app_channel;
use gorca_ingress::IngressConfig;
use gorca_mirror::{MirrorRead, mirror};
use gorca_model::{
    ConnectorId, Freshness, LocalId, Lookup, NodeSnapshot, Politeness, PropMask, Role,
    SnapshotBatch, StateSet,
};
use std::sync::Arc;

mod fuse_tests;

fn app() -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial: 1,
    }
}

fn key(n: u64) -> NodeKey {
    NodeKey {
        app: app(),
        local: LocalId(n),
    }
}

struct Rig {
    actor: AppActor,
    port: gorca_connector_api::AppPort,
    read: gorca_mirror::MirrorHandle,
    inbox: crate::reader::ReaderInbox,
}

fn rig(cfg: IngressConfig) -> Rig {
    rig_settings(cfg, gorca_config::Settings::default())
}

fn rig_settings(cfg: IngressConfig, settings: gorca_config::Settings) -> Rig {
    let ch = app_channel(app(), cfg);
    let (writer, read) = mirror();
    let (tx, inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    Rig {
        actor: AppActor::new(app(), writer, ch.ingress, ch.control, links)
            .with_settings(Arc::new(arc_swap::ArcSwap::from_pointee(settings))),
        port: ch.port,
        read,
        inbox,
    }
}

fn snap(n: u64) -> Arc<NodeSnapshot> {
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name(None)
            .with_have(gorca_model::PropMask::PRESENT)
            .with_test_source(Role::Button, StateSet::empty()),
    )
}

fn snap_role(n: u64, role: Role, name: &str) -> Arc<NodeSnapshot> {
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from(name)))
            .with_have(PropMask::PRESENT | PropMask::PARENT)
            .with_test_source(role, StateSet::empty()),
    )
}

#[test]
fn focus_goes_to_the_focus_lane_and_snapshots_fill_the_mirror() {
    let mut r = rig(IngressConfig::default());
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap(1)],
            ..Default::default()
        })
        .unwrap();
    r.port.push(NodeEvent::FocusChanged { node: key(1) });
    r.port.push(NodeEvent::FocusChanged { node: key(2) });
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.events, 1, "focus events are coalesced");
    assert_eq!(route.forwarded_to_focus_lane, 1);
    assert!(r.read.get(key(1)).hit().is_some());
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::FocusChanged { node })) if node == key(2)
    ));
}

#[test]
fn removal_tombstones_the_mirror_and_tells_the_reader() {
    let mut r = rig(IngressConfig::default());
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap(1)],
            ..Default::default()
        })
        .unwrap();
    r.actor.pump(Instant::now());
    r.port.push(NodeEvent::NodeRemoved { node: key(1) });
    r.actor.pump(Instant::now());
    assert_eq!(r.read.get(key(1)), Lookup::Gone);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::NodeRemoved(
            _
        )))
    ));
}

#[test]
fn property_noise_invalidates_the_mirror_and_wakes_nobody() {
    let mut r = rig(IngressConfig::default());
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap(1)],
            ..Default::default()
        })
        .unwrap();
    r.actor.pump(Instant::now());
    r.port.push(NodeEvent::PropertiesChanged {
        node: key(1),
        mask: PropMask::NAME,
    });
    let route = r.actor.pump(Instant::now());
    assert_eq!(
        route.forwarded_to_focus_lane + route.forwarded_to_background,
        0
    );
    assert!(!r.actor.resync_needed(), "the table invalidated precisely");
    let v = r.read.view(key(1)).hit().unwrap();
    assert!(v.stale.contains(PropMask::NAME));
    assert!(r.inbox.poll().is_none());
}

#[test]
fn a_flood_ends_with_a_lazy_resync_and_a_healthy_app() {
    let mut r = rig(IngressConfig {
        max_keys: 8,
        ..IngressConfig::default()
    });
    for n in 0..100 {
        r.port.push(NodeEvent::ChildrenChanged { node: key(n) });
    }
    let route = r.actor.pump(Instant::now());
    let dirty = route.resync.expect("flooded ingress yields a resync set");
    assert!(dirty.contains(key(99)));
    assert_eq!(*r.actor.health(), AppHealth::Healthy);
}

#[test]
fn a_full_background_lane_drops_and_requests_a_resync() {
    let mut r = rig(IngressConfig::default());
    for i in 0..70 {
        r.port.push(NodeEvent::Announcement {
            node: None,
            text: Arc::from(format!("a{i}")),
            politeness: Politeness::Polite,
        });
    }
    let route = r.actor.pump(Instant::now());
    assert_eq!(
        route.forwarded_to_background, 16,
        "ingress caps announcements per drain"
    );
    assert_eq!(route.dropped_background, 0);
    // Fill the lane to its bound, then overflow it.
    for round in 0..6 {
        for i in 0..16 {
            r.port.push(NodeEvent::Announcement {
                node: None,
                text: Arc::from(format!("r{round}-{i}")),
                politeness: Politeness::Polite,
            });
        }
        r.actor.pump(Instant::now());
    }
    assert!(r.actor.resync_needed());
}

fn announcement_parts(m: &crate::reader::ReaderMsg) -> Option<(Option<NodeKey>, String, bool)> {
    if let crate::reader::ReaderMsg::Background(BackgroundMsg::Announcement {
        node,
        text,
        withheld,
        ..
    }) = m
    {
        Some((*node, text.to_string(), *withheld))
    } else {
        None
    }
}

#[test]
fn a_secret_live_region_announcement_is_withheld_before_extensions_or_reader() {
    // M-1 core probe: a password node with a live-region announcement carrying a canary is
    // stripped in the app actor, before extension hooks and before the background lane.
    let mut r = rig(IngressConfig::default());
    let actor = r.actor;
    r.actor = actor.with_ext(Arc::new(FakeExt));
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap_role(2, Role::PasswordEntry, "Password")],
            ..Default::default()
        })
        .unwrap();
    for text in ["SUPERSECRET-PW", "rewrite"] {
        r.port.push(NodeEvent::Announcement {
            node: Some(key(2)),
            text: Arc::from(text),
            politeness: Politeness::Polite,
        });
    }
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_background, 2);
    let mut got = Vec::new();
    while let Some(m) = r.inbox.poll() {
        assert!(
            !matches!(
                m,
                crate::reader::ReaderMsg::Background(BackgroundMsg::ExtSay { .. })
            ),
            "a secret announcement must not reach an extension hook: {m:?}"
        );
        if let Some(parts) = announcement_parts(&m) {
            got.push(parts);
        }
    }
    assert_eq!(got.len(), 2);
    for (node, text, withheld) in got {
        assert!(withheld, "secret announcement must be marked withheld");
        assert_eq!(text, "", "raw secret text must be stripped");
        assert_eq!(node, Some(key(2)));
    }
}

#[test]
fn an_announcement_in_an_x5_sensitive_app_is_withheld() {
    let mut r = rig(IngressConfig::default());
    r.port
        .lifecycle(AppLifecycle::Appeared(app_info(
            "KeePassXC",
            "gtk",
            Some("keepassxc"),
        )))
        .unwrap();
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap_recorded(2, "vault")],
            ..Default::default()
        })
        .unwrap();
    r.port.push(NodeEvent::Announcement {
        node: Some(key(2)),
        text: Arc::from("x5-canary"),
        politeness: Politeness::Polite,
    });
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_background, 1);
    let m = r.inbox.poll().expect("announcement at the Reader");
    let (node, text, withheld) = announcement_parts(&m).expect("announcement message");
    assert!(withheld);
    assert_eq!(text, "");
    assert_eq!(node, Some(key(2)));
}

#[test]
fn an_announcement_under_a_secret_ancestor_is_withheld() {
    let root = Arc::new(
        (*snap_role(1, Role::Dialog, "Unlock"))
            .clone()
            .force_secret(),
    );
    let child = Arc::new(
        (*snap_role(2, Role::Label, "inside"))
            .clone()
            .with_parent(Some(key(1))),
    );
    let mut r = rig(IngressConfig::default());
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![root, child],
            ..Default::default()
        })
        .unwrap();
    r.port.push(NodeEvent::Announcement {
        node: Some(key(2)),
        text: Arc::from("ancestor-canary"),
        politeness: Politeness::Polite,
    });
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_background, 1);
    let m = r.inbox.poll().expect("announcement");
    let (_, text, withheld) = announcement_parts(&m).expect("announcement message");
    assert!(withheld);
    assert_eq!(text, "");
}

#[test]
fn an_announcement_in_an_x10_private_window_is_withheld_but_a_normal_sibling_is_not() {
    fn tree_snap(n: u64, parent: Option<u64>, name: &str) -> Arc<NodeSnapshot> {
        let s = snap_recorded(n, name);
        Arc::new((*s).clone().with_parent(parent.map(key)))
    }
    let spy = Spy::default();
    let (mut r, ftx) = spy_rig(&spy);
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![
                tree_snap(1, None, "Browser"),
                tree_snap(10, Some(1), "Private Page"),
                tree_snap(11, Some(10), "Private child"),
                tree_snap(20, Some(1), "Normal Page"),
            ],
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    ftx.try_send(FillMsg::SecretWindow { window: key(10) })
        .unwrap();
    drain_fusion(&mut r);
    for (n, text) in [(11u64, "private-canary"), (20, "normal-note")] {
        r.port.push(NodeEvent::Announcement {
            node: Some(key(n)),
            text: Arc::from(text),
            politeness: Politeness::Polite,
        });
    }
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_background, 2);
    let mut got = [None, None];
    while let Some(m) = r.inbox.poll() {
        if let Some((node, text, withheld)) = announcement_parts(&m) {
            let idx = match node {
                Some(k) if k == key(11) => 0,
                Some(k) if k == key(20) => 1,
                other => panic!("unexpected node {other:?}"),
            };
            got[idx] = Some((text, withheld));
        }
    }
    assert_eq!(got[0], Some((String::new(), true)));
    assert_eq!(got[1], Some(("normal-note".to_string(), false)));
}

#[test]
fn a_retired_actor_writes_nothing_to_the_directory_or_reader() {
    // S-1: after preemption sets the retired latch, a racing pump cannot recreate the old app's
    // directory entries or emit a focus/background message after AppGone.
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, read) = mirror();
    let (tx, mut inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let dir = Arc::new(crate::directory::MirrorDirectory::new());
    dir.insert(app(), &read);
    let retired = Arc::new(AtomicBool::new(false));
    let mut actor = AppActor::new(app(), writer, ch.ingress, ch.control, links)
        .with_directory(Arc::clone(&dir))
        .with_retired(Arc::clone(&retired));
    let port = ch.port;
    actor.pump(Instant::now());
    retired.store(true, Ordering::Release);
    let mut info = app_info("old-app", "gtk", Some("old-exe"));
    info.root = Some(key(1));
    port.lifecycle(AppLifecycle::Appeared(info)).unwrap();
    port.push(NodeEvent::FocusChanged { node: key(1) });
    port.push(NodeEvent::Announcement {
        node: Some(key(1)),
        text: Arc::from("late"),
        politeness: Politeness::Polite,
    });
    let route = actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_focus_lane, 0);
    assert_eq!(route.forwarded_to_background, 0);
    assert!(inbox.poll().is_none(), "no post-retire Reader message");
    assert_eq!(dir.app_name(app()), None, "no post-retire directory write");
    assert_eq!(dir.app_root(app()), None);
}

#[test]
fn owner_gone_marks_the_app_gone_and_notifies_the_reader() {
    let mut r = rig(IngressConfig::default());
    r.port.lifecycle(AppLifecycle::Gone).unwrap();
    let route = r.actor.pump(Instant::now());
    assert!(route.gone);
    assert_eq!(*r.actor.health(), AppHealth::Gone);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::AppGone(_)))
    ));
}

#[test]
fn hung_transition_tells_the_reader_once() {
    let mut r = rig(IngressConfig::default());
    let now = Instant::now();
    let t = || HealthMsg::Timeout {
        class: gorca_rt::BudgetClass::Interactive,
    };
    r.actor.on_health(t(), now);
    r.actor.on_health(t(), now);
    r.actor.on_health(t(), now);
    assert!(matches!(r.actor.health(), AppHealth::Hung { .. }));
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::AppHung(_)))
    ));
    assert!(r.inbox.poll().is_none());
}

fn shell_info() -> gorca_model::AppInfo {
    gorca_model::AppInfo {
        toolkit: Arc::from("clutter"),
        app_name: Arc::from("gnome-shell"),
        pid: None,
        connector_kind: gorca_model::ConnectorKind::Atspi,
        verified_shell: true,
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
    }
}

fn app_info(name: &str, toolkit: &str, exe: Option<&str>) -> gorca_model::AppInfo {
    gorca_model::AppInfo {
        toolkit: Arc::from(toolkit),
        app_name: Arc::from(name),
        pid: None,
        connector_kind: gorca_model::ConnectorKind::Atspi,
        verified_shell: false,
        dump_complete: false,
        exe: exe.map(Arc::from),
        evidence: Box::default(),
        same_uid: true,
        text_unit: gorca_model::TextUnit::Scalar,
        text_insert_slack: 0,
        edit_quirks: gorca_model::EditQuirks::default(),
        page_events_settle_ms: 0,
        web_engine: gorca_model::WebEngine::None,
        root: None,
        sem_tables: None,
    }
}

fn snap_recorded(n: u64, name: &str) -> Arc<NodeSnapshot> {
    use gorca_model::sem::{Avail, Group, GroupMask, SemRole, Semantics, SrcRecord};
    let mut known = GroupMask::EMPTY;
    for g in [Group::Role, Group::Name] {
        known.set(g, true);
    }
    let rec = SrcRecord {
        sem: Semantics {
            role: SemRole::StaticText,
            avail: Avail::Enabled,
            ..Semantics::default()
        },
        name: Some(Arc::from(name)),
        known,
        ..SrcRecord::default()
    };
    // A real connector snapshot carries its parent reference (`PARENT`) when parented.
    Arc::new(
        (*snap(n))
            .clone()
            .with_have(PropMask::PRESENT | PropMask::PARENT)
            .with_name(Some(Arc::from(name)))
            .with_sem(gorca_model::NodeSem {
                rec: Some(Arc::new(rec)),
                entry: None,
            }),
    )
}

fn terminal_snap(n: u64, name: &str) -> Arc<NodeSnapshot> {
    use gorca_model::sem::{Group, GroupMask, SemRole, Semantics, SrcRecord};
    let mut known = GroupMask::EMPTY;
    for g in [Group::Role, Group::Name] {
        known.set(g, true);
    }
    let rec = SrcRecord {
        sem: Semantics {
            role: SemRole::Terminal,
            ..Semantics::default()
        },
        name: Some(Arc::from(name)),
        known,
        ..SrcRecord::default()
    };
    Arc::new(
        (*snap(n))
            .clone()
            .with_name(Some(Arc::from(name)))
            .with_sem(gorca_model::NodeSem {
                rec: Some(Arc::new(rec)),
                entry: None,
            }),
    )
}

fn rig_with_plugins(
    service: Arc<dyn crate::plugin_port::PluginService>,
    dir: Arc<crate::directory::MirrorDirectory>,
) -> Rig {
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, read) = mirror();
    let (tx, inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    Rig {
        actor: AppActor::new(app(), writer, ch.ingress, ch.control, links)
            .with_plugins(service)
            .with_directory(dir),
        port: ch.port,
        read,
        inbox,
    }
}

fn drain_fusion(r: &mut Rig) {
    for _ in 0..1000 {
        r.actor.pump(Instant::now());
        if r.actor.fuse_work_left() == 0 {
            return;
        }
    }
    panic!("fusion did not drain");
}

#[test]
fn x5_sensitive_app_identity_marks_snapshots_and_fused_entries_secret() {
    // Shipped default: KeePassXC matches by name, executable or the stripped Flatpak id.
    for (name, toolkit, exe) in [
        ("KeePassXC", "gtk", Some("keepassxc")),
        ("Bitwarden", "gtk", Some("flatpak:com.bitwarden.desktop")),
        ("Seahorse", "gtk", Some("seahorse")),
    ] {
        let mut r = rig(IngressConfig::default());
        r.port
            .lifecycle(AppLifecycle::Appeared(app_info(name, toolkit, exe)))
            .unwrap();
        r.port
            .push_snapshot(SnapshotBatch {
                nodes: vec![snap_recorded(1, "vault-canary")],
                ..Default::default()
            })
            .unwrap();
        drain_fusion(&mut r);
        let s = r.read.get(key(1)).hit().expect("node");
        assert!(s.is_sensitive(), "{name}/{toolkit}/{exe:?}");
        let e = s.sem().entry.as_ref().expect("fused entry");
        assert!(
            e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET),
            "{name}: entry flags {:?}",
            e.sem.flags
        );

        // The actor marks fill replies and control pushes too, even without a fused entry.
        r.port
            .push_snapshot(SnapshotBatch {
                nodes: vec![snap(2)],
                ..Default::default()
            })
            .unwrap();
        drain_fusion(&mut r);
        assert!(
            r.read.get(key(2)).hit().expect("node").is_sensitive(),
            "{name}: snapshot without a record is marked"
        );
    }

    // An ordinary application is not marked.
    let mut r = rig(IngressConfig::default());
    r.port
        .lifecycle(AppLifecycle::Appeared(app_info(
            "Files",
            "gtk",
            Some("nautilus"),
        )))
        .unwrap();
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap_recorded(1, "plain")],
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    assert!(!r.read.get(key(1)).hit().expect("node").is_sensitive());
}

#[test]
fn x10_private_window_fill_msg_marks_the_window_subtree_secret_sticky() {
    fn tree_snap(n: u64, parent: Option<u64>, name: &str) -> Arc<NodeSnapshot> {
        let s = snap_recorded(n, name);
        Arc::new((*s).clone().with_parent(parent.map(key)))
    }
    let (mut r, ftx) = spy_rig(&Spy::default());
    let nodes = vec![
        tree_snap(1, None, "Browser"),
        tree_snap(10, Some(1), "Private Page"),
        tree_snap(11, Some(10), "Address bar"),
        tree_snap(12, Some(11), "private-chrome-text"),
        tree_snap(20, Some(1), "Normal Page"),
        tree_snap(21, Some(20), "Normal address bar"),
    ];
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: nodes.clone(),
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    for n in [10, 11, 12, 20, 21] {
        let s = r.read.get(key(n)).hit().expect("mirrored node");
        assert!(!s.is_sensitive(), "node {n} is visible before detection");
    }
    ftx.try_send(FillMsg::SecretWindow { window: key(10) })
        .unwrap();
    drain_fusion(&mut r);
    for n in [10, 11, 12] {
        let s = r.read.get(key(n)).hit().expect("mirrored node");
        assert!(
            s.is_sensitive(),
            "private window node {n} must be sensitive"
        );
        assert!(
            s.sem()
                .entry
                .as_ref()
                .is_some_and(|e| e.sem.flags.contains(gorca_model::sem::SemFlags::SECRET)),
            "private window node {n} fused entry must carry SECRET"
        );
    }
    for n in [1, 20, 21] {
        let s = r.read.get(key(n)).hit().expect("mirrored node");
        assert!(!s.is_sensitive(), "normal node {n} must stay visible");
    }
    // A later snapshot inside the private subtree is marked too; one in the normal window not.
    let later = vec![
        tree_snap(13, Some(11), "later-private"),
        tree_snap(22, Some(20), "later-normal"),
    ];
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: later,
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    assert!(
        r.read
            .get(key(13))
            .hit()
            .expect("later private")
            .is_sensitive()
    );
    assert!(
        !r.read
            .get(key(22))
            .hit()
            .expect("later normal")
            .is_sensitive()
    );
}

#[test]
fn x5_sensitive_app_list_is_configuration_data() {
    // A custom list adds an app and the empty list disables X-5 matching completely.
    let mut custom = gorca_config::Settings::default();
    custom.security.sensitive_apps = vec!["Vault*".to_owned(), "org.example.Vault".to_owned()];
    let mut r = rig_settings(IngressConfig::default(), custom);
    r.port
        .lifecycle(AppLifecycle::Appeared(app_info(
            "Other",
            "gtk",
            Some("flatpak:org.example.Vault"),
        )))
        .unwrap();
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap_recorded(1, "vault-canary")],
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    assert!(r.read.get(key(1)).hit().expect("node").is_sensitive());
    // Once matched, an app stays sensitive for its lifetime.
    let mut off = gorca_config::Settings::default();
    off.security.sensitive_apps.clear();
    let mut r = rig_settings(IngressConfig::default(), off);
    r.port
        .lifecycle(AppLifecycle::Appeared(app_info(
            "KeePassXC",
            "gtk",
            Some("keepassxc"),
        )))
        .unwrap();
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![snap_recorded(1, "vault-canary")],
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    assert!(!r.read.get(key(1)).hit().expect("node").is_sensitive());
}

fn selected(n: u64) -> NodeEvent {
    NodeEvent::PropertiesChanged {
        node: key(n),
        mask: PropMask::STATES | PropMask::SELECTED_NOW,
    }
}

#[test]
fn the_shell_forwards_only_the_newest_selection_of_a_batch() {
    let mut r = rig(IngressConfig::default());
    r.port
        .lifecycle(AppLifecycle::Appeared(shell_info()))
        .unwrap();
    r.port.push(selected(1));
    r.port.push(selected(2));
    r.port.push(selected(3));
    let route = r.actor.pump(Instant::now());
    assert!(r.actor.profile().speak_selection);
    assert_eq!(route.forwarded_to_focus_lane, 1);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::ItemSelected { node })) if node == key(3)
    ));
    assert!(r.inbox.poll().is_none());
}

#[test]
fn a_spoofed_shell_never_speaks_selection() {
    let mut r = rig(IngressConfig::default());
    let mut info = shell_info();
    info.verified_shell = false;
    r.port.lifecycle(AppLifecycle::Appeared(info)).unwrap();
    r.port.push(selected(1));
    let route = r.actor.pump(Instant::now());
    assert!(!r.actor.profile().speak_selection);
    assert_eq!(route.forwarded_to_focus_lane, 0);
    assert!(r.inbox.poll().is_none());
}

#[test]
fn other_apps_never_speak_selection_but_a_selected_focus_is_an_s1_change() {
    let mut r = rig(IngressConfig::default());
    r.port.push(selected(1));
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_focus_lane, 0, "not the focus: nothing");
    assert!(r.inbox.poll().is_none());
    // The focused node of an ordinary app that becomes `selected` is a state change like any
    // other (IC-3 against the real daemon: it used to be dropped as selection speech).
    r.port.push(NodeEvent::FocusChanged { node: key(2) });
    r.actor.pump(Instant::now());
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(
            FocusLaneMsg::FocusChanged { .. }
        ))
    ));
    r.port.push(selected(2));
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_focus_lane, 1);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::StateChanged { node, .. })) if node == key(2)
    ));
    assert!(r.inbox.poll().is_none());
}

// ---- B-1 5.1: the invalidation table, the policy inputs and the fill wiring ----

use gorca_mirror::fill::{FillCtx, FillEffect, FillEffects, FillOp, FillPolicy};
use gorca_model::{TextDelta, WindowKind};
use gorca_rt::BudgetClass;
use std::sync::Mutex;

fn node(n: u64, role: Role, parent: Option<u64>) -> Arc<NodeSnapshot> {
    let mut s = (*snap(n)).clone();
    s.set_test_role(role);
    s.set_name(Some(Arc::from(format!("n{n}"))));
    s.set_parent(parent.map(key));
    Arc::new(s.with_test_record())
}

fn fill_node(r: &mut Rig, nodes: Vec<Arc<NodeSnapshot>>) {
    r.port
        .push_snapshot(SnapshotBatch {
            nodes,
            ..Default::default()
        })
        .unwrap();
    r.actor.pump(Instant::now());
}

fn stale(r: &Rig, n: u64) -> PropMask {
    r.read.view(key(n)).hit().unwrap().stale
}

#[test]
fn every_row_of_the_invalidation_table_marks_the_right_fields() {
    let mut r = rig(IngressConfig::default());
    fill_node(
        &mut r,
        (1..=8).map(|n| node(n, Role::Button, None)).collect(),
    );
    let ev = |e| r.port.push(e);
    ev(NodeEvent::PropertiesChanged {
        node: key(1),
        mask: PropMask::STATES | PropMask::BOUNDS,
    });
    ev(NodeEvent::ChildrenChanged { node: key(2) });
    ev(NodeEvent::TextChanged {
        node: key(3),
        delta: TextDelta::Replaced { text: None },
    });
    ev(NodeEvent::ActiveDescendantChanged {
        container: key(4),
        child: Some(key(8)),
    });
    ev(NodeEvent::WindowEvent {
        node: key(5),
        kind: WindowKind::Activate,
    });
    ev(NodeEvent::CaretMoved {
        node: key(6),
        offset: 1,
        origin: gorca_model::CaretOrigin::Unknown,
    });
    ev(NodeEvent::SelectionChanged { node: key(7) });
    r.actor.pump(Instant::now());
    assert_eq!(
        stale(&r, 1),
        PropMask::STATES | PropMask::BOUNDS,
        "IC-24: a bounds event invalidates BOUNDS (ADR-0006 17)"
    );
    assert_eq!(stale(&r, 2), PropMask::CHILDREN);
    assert_eq!(stale(&r, 3), PropMask::NAME | PropMask::VALUE);
    assert_eq!(stale(&r, 4), PropMask::STATES);
    assert_eq!(stale(&r, 5), PropMask::STATES | PropMask::NAME);
    for n in [6, 7, 8] {
        assert_eq!(stale(&r, n), PropMask::empty(), "node {n}: no effect");
    }
}

#[test]
fn removal_and_window_destroy_tombstone_and_dirty_the_parent() {
    let mut r = rig(IngressConfig::default());
    fill_node(
        &mut r,
        vec![
            node(1, Role::Panel, None),
            node(2, Role::Button, Some(1)),
            node(3, Role::Window, None),
        ],
    );
    r.port.push(NodeEvent::NodeRemoved { node: key(2) });
    r.port.push(NodeEvent::WindowEvent {
        node: key(3),
        kind: WindowKind::Destroy,
    });
    r.actor.pump(Instant::now());
    assert_eq!(r.read.get(key(2)), Lookup::Gone);
    assert_eq!(r.read.get(key(3)), Lookup::Gone);
    assert_eq!(stale(&r, 1), PropMask::CHILDREN);
    assert_eq!(r.read.stats().tombstones, 2);
}

/// P9-3: a name change of an inner label also invalidates the names of ancestors that derive
/// theirs from content, up to and including the first that does not.
#[test]
fn a_name_change_reaches_content_named_ancestors() {
    let mut r = rig(IngressConfig::default());
    fill_node(
        &mut r,
        vec![
            node(1, Role::Window, None),
            node(2, Role::Panel, Some(1)),
            node(3, Role::Button, Some(2)),
            node(4, Role::Label, Some(3)),
            node(5, Role::Button, Some(4)),
        ],
    );
    r.port.push(NodeEvent::PropertiesChanged {
        node: key(4),
        mask: PropMask::NAME,
    });
    r.actor.pump(Instant::now());
    assert_eq!(stale(&r, 4), PropMask::NAME);
    assert_eq!(stale(&r, 3), PropMask::NAME, "button: named from content");
    assert_eq!(stale(&r, 2), PropMask::NAME, "the panel stops the climb");
    assert_eq!(stale(&r, 1), PropMask::empty(), "beyond the stop");
    assert_eq!(stale(&r, 5), PropMask::empty(), "descendants are untouched");
}

#[test]
fn a_flood_invalidates_the_dirty_nodes_and_dirty_all_is_o1() {
    let mut r = rig(IngressConfig {
        max_keys: 8,
        ..IngressConfig::default()
    });
    fill_node(
        &mut r,
        (1..=3).map(|n| node(n, Role::Button, None)).collect(),
    );
    // Overflow the key table: the batch ends with dirty-all.
    for n in (100..200).chain(1..=3) {
        r.port.push(NodeEvent::ChildrenChanged { node: key(n) });
    }
    let route = r.actor.pump(Instant::now());
    assert!(route.resync.is_some());
    for n in 1..=3 {
        assert_eq!(
            stale(&r, n),
            PropMask::ALL,
            "dirty nodes are stale, not dropped"
        );
    }
}

#[test]
fn only_the_focused_nodes_state_change_reaches_the_reader() {
    let mut r = rig(IngressConfig::default());
    fill_node(
        &mut r,
        (1..=2).map(|n| node(n, Role::CheckBox, None)).collect(),
    );
    r.port.push(NodeEvent::FocusChanged { node: key(1) });
    r.actor.pump(Instant::now());
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(
            FocusLaneMsg::FocusChanged { .. }
        ))
    ));
    for n in [1, 1, 2] {
        r.port.push(NodeEvent::PropertiesChanged {
            node: key(n),
            mask: PropMask::STATES,
        });
    }
    r.port.push(NodeEvent::PropertiesChanged {
        node: key(1),
        mask: PropMask::DESCRIPTION,
    });
    let route = r.actor.pump(Instant::now());
    assert_eq!(
        route.forwarded_to_focus_lane, 1,
        "one S1 message, for node 1"
    );
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::StateChanged { node, .. })) if node == key(1)
    ));
    assert!(r.inbox.poll().is_none());
}

#[derive(Clone, Default)]
struct Spy {
    seen: Arc<Mutex<Vec<String>>>,
    on_demand: Arc<Mutex<Vec<FillEffect>>>,
}

impl FillPolicy for Spy {
    fn name(&self) -> &'static str {
        "spy"
    }
    fn step(
        &mut self,
        cx: &FillCtx<'_>,
        input: gorca_mirror::fill::FillInput<'_>,
        out: &mut FillEffects,
    ) {
        use gorca_mirror::fill::FillInput as I;
        let tag = match &input {
            I::Appeared { .. } => "appeared".to_owned(),
            I::Ready => "ready".to_owned(),
            I::Events(e) => {
                // The invalidation of 5.1 is already applied when the policy sees the batch.
                let n = e.iter().find_map(NodeEvent::node);
                let stale = n.and_then(|k| cx.mirror.view(k).hit()).map(|v| v.stale);
                format!("events:{}:{:?}", e.len(), stale)
            }
            I::Resync { .. } => "resync".to_owned(),
            I::Demand { why, outcome, .. } => format!("demand:{why:?}:{outcome:?}"),
            I::FocusSettled { .. } => "settled".to_owned(),
            I::WindowActivated { .. } => "window".to_owned(),
            I::Reply { .. } => "reply".to_owned(),
            I::Tick => "tick".to_owned(),
        };
        if tag != "tick"
            && let Ok(mut s) = self.seen.lock()
        {
            s.push(tag);
        }
        if matches!(input, I::Demand { .. })
            && let Ok(mut q) = self.on_demand.lock()
        {
            out.extend(q.drain(..));
        }
    }
    fn memory_bytes(&self) -> usize {
        0
    }
}

fn spy_rig(spy: &Spy) -> (Rig, mpsc::Sender<FillMsg>) {
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, read) = gorca_mirror::mirror_for(app(), None);
    let (tx, inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let (ftx, frx) = mpsc::channel(16);
    let actor = AppActor::new(app(), writer, ch.ingress, ch.control, links)
        .with_policy(
            Box::new(spy.clone()),
            gorca_mirror::FillLimits::default(),
            None,
        )
        .with_fill_channel(frx);
    (
        Rig {
            actor,
            port: ch.port,
            read,
            inbox,
        },
        ftx,
    )
}

#[test]
fn the_policy_sees_events_after_the_invalidation_and_demands_drive_requests() {
    let spy = Spy::default();
    let (mut r, ftx) = spy_rig(&spy);
    fill_node(&mut r, vec![node(1, Role::Button, None)]);
    r.port.push(NodeEvent::PropertiesChanged {
        node: key(1),
        mask: PropMask::NAME,
    });
    r.actor.pump(Instant::now());
    assert_eq!(
        spy.seen.lock().unwrap().last().map(String::as_str),
        Some("events:1:Some(PropMask(NAME))")
    );
    // A Reader demand reaches the policy, whose Fetch effect is issued under its class.
    spy.on_demand.lock().unwrap().push(FillEffect::Request {
        op: FillOp::Fetch {
            node: key(1),
            want: PropMask::PRESENT,
        },
        class: BudgetClass::Interactive,
    });
    ftx.try_send(FillMsg::Demand {
        node: key(1),
        why: gorca_mirror::fill::DemandWhy::Focus,
        outcome: gorca_mirror::fill::DemandOutcome::Miss,
    })
    .unwrap();
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.issued.len(), 1);
    assert_eq!(route.issued[0].class, BudgetClass::Interactive);
    assert!(
        spy.seen
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.starts_with("demand:Focus:Miss"))
    );
}

#[test]
fn the_policy_hears_of_the_app_with_its_root_and_identity_before_the_first_focus() {
    let spy = Spy::default();
    let (mut r, _ftx) = spy_rig(&spy);
    let mut info = shell_info();
    info.dump_complete = true;
    info.root = Some(key(1));
    // Announced: no event has come from the application yet.
    r.port.lifecycle(AppLifecycle::Appeared(info)).unwrap();
    r.port.lifecycle(AppLifecycle::Ready).unwrap();
    r.actor.pump(Instant::now());
    assert_eq!(
        spy.seen.lock().unwrap().as_slice(),
        ["appeared", "ready"],
        "the policy knows the app before anything happens in it"
    );
    // Then the first focus.
    r.port.push(NodeEvent::FocusChanged { node: key(1) });
    r.actor.pump(Instant::now());
    let seen = spy.seen.lock().unwrap().clone();
    assert_eq!(seen[0], "appeared");
    assert!(
        r.actor.profile().speak_selection,
        "the identity is in place"
    );
    // An announcement without a root (a connector that has none) gives the policy no Appeared.
    let spy2 = Spy::default();
    let (mut r2, _f2) = spy_rig(&spy2);
    r2.port
        .lifecycle(AppLifecycle::Appeared(shell_info()))
        .unwrap();
    r2.actor.pump(Instant::now());
    assert!(spy2.seen.lock().unwrap().is_empty());
}

#[test]
fn a_fill_reply_is_applied_with_the_late_reply_rules() {
    let spy = Spy::default();
    let (mut r, ftx) = spy_rig(&spy);
    spy.on_demand.lock().unwrap().push(FillEffect::Request {
        op: FillOp::Fetch {
            node: key(1),
            want: PropMask::PRESENT,
        },
        class: BudgetClass::Interactive,
    });
    ftx.try_send(FillMsg::Demand {
        node: key(1),
        why: gorca_mirror::fill::DemandWhy::NavStep,
        outcome: gorca_mirror::fill::DemandOutcome::Miss,
    })
    .unwrap();
    let issued = r.actor.pump(Instant::now()).issued;
    let f = &issued[0];
    // The node is removed while the request is in flight: the late reply must not revive it.
    r.port.push(NodeEvent::NodeRemoved { node: key(1) });
    r.actor.pump(Instant::now());
    r.actor.on_fill_reply(
        f.id,
        f.issued_at,
        Ok(gorca_connector_api::BackendReply::Node(node(
            1,
            Role::Button,
            None,
        ))),
        Instant::now(),
    );
    assert_eq!(r.read.get(key(1)), Lookup::Gone);
    assert_eq!(r.actor.fill_stats().dropped_tombstoned, 1);
}

#[test]
fn reader_fetch_replies_are_applied_and_gone_tombstones() {
    let spy = Spy::default();
    let (mut r, ftx) = spy_rig(&spy);
    ftx.try_send(FillMsg::ReaderFetch {
        node: key(1),
        issued_at: 0,
        result: Ok(node(1, Role::Button, None)),
    })
    .unwrap();
    ftx.try_send(FillMsg::ReaderFetch {
        node: key(2),
        issued_at: 0,
        result: Err(gorca_connector_api::BackendError::Gone),
    })
    .unwrap();
    r.actor.pump(Instant::now());
    assert!(r.read.get(key(1)).hit().is_some());
    assert_eq!(r.read.get(key(2)), Lookup::Gone);
}

#[test]
fn a_gone_app_releases_its_mirror_at_once() {
    let mut r = rig(IngressConfig::default());
    fill_node(
        &mut r,
        (1..=10).map(|n| node(n, Role::Button, None)).collect(),
    );
    r.port.lifecycle(AppLifecycle::Gone).unwrap();
    let route = r.actor.pump(Instant::now());
    assert!(route.gone);
    assert_eq!(r.read.get(key(1)), Lookup::Gone);
    assert_eq!(r.read.get(key(999)), Lookup::Gone);
    assert_eq!(r.read.stats().live, 0);
}

#[test]
fn only_a_verified_shell_is_protected_and_may_dump() {
    let mut r = rig(IngressConfig::default());
    let mut info = shell_info();
    info.dump_complete = true;
    r.port.lifecycle(AppLifecycle::Appeared(info)).unwrap();
    r.actor.pump(Instant::now());
    assert!(r.actor.profile().speak_selection);
    // An unverified app that claims to be complete is still not a dump candidate: the flag is
    // the connector's verdict, carried in AppInfo, and nothing else sets it.
    let mut r2 = rig(IngressConfig::default());
    let mut spoof = shell_info();
    spoof.verified_shell = false;
    spoof.dump_complete = false;
    r2.port.lifecycle(AppLifecycle::Appeared(spoof)).unwrap();
    r2.actor.pump(Instant::now());
    assert!(!r2.actor.profile().speak_selection);
}

#[test]
fn the_focused_app_is_protected_from_global_shedding_until_the_focus_leaves() {
    let focused = Arc::new(gorca_rt::FocusedApp::new());
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, _read) = mirror();
    let (tx, _inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let mut actor = AppActor::new(app(), writer, ch.ingress, ch.control, links)
        .with_focused(Arc::clone(&focused));
    actor.pump(Instant::now());
    assert!(!actor.mirror_protected());
    focused.publish(app());
    actor.pump(Instant::now());
    assert!(actor.mirror_protected(), "the focused app is protected");
    focused.demote();
    actor.pump(Instant::now());
    assert!(!actor.mirror_protected());
}

#[test]
fn text_events_of_a_focused_but_unprotected_app_are_counted_not_silently_lost() {
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, _read) = mirror();
    let (tx, _inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let (ttx, mut trx) = tokio::sync::mpsc::channel(8);
    let focused = Arc::new(gorca_rt::FocusedApp::new());
    let mut actor = AppActor::new(app(), writer, ch.ingress, ch.control, links)
        .with_text(TextLink {
            tx: ttx,
            dropped: Arc::default(),
        })
        .with_focused(Arc::clone(&focused));
    let port = ch.port;
    let caret = |n, offset| NodeEvent::CaretMoved {
        node: key(n),
        offset,
        origin: gorca_model::CaretOrigin::Unknown,
    };
    // The app has a focus of its own, but nobody published it as the owner yet.
    port.push(NodeEvent::FocusChanged { node: key(1) });
    port.push(caret(1, 1));
    port.push(NodeEvent::SelectionChanged { node: key(1) });
    let route = actor.pump(Instant::now());
    assert_eq!(route.text_unprotected, 2);
    assert_eq!(actor.text_events_unprotected(), 2);
    assert!(trx.try_recv().is_err(), "nothing was forwarded");
    // Once the Reader earned the protection the events flow and nothing more is counted.
    focused.publish(app());
    port.push(caret(1, 5));
    let route = actor.pump(Instant::now());
    assert_eq!(route.text_unprotected, 0);
    assert_eq!(actor.text_events_unprotected(), 2);
    assert!(trx.try_recv().is_ok());
}

#[test]
fn caret_events_coalesced_before_a_pump_keep_only_the_newest_and_are_counted() {
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, _read) = mirror();
    let (tx, _inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let (ttx, mut trx) = tokio::sync::mpsc::channel(8);
    let focused = Arc::new(gorca_rt::FocusedApp::new());
    let mut actor = AppActor::new(app(), writer, ch.ingress, ch.control, links)
        .with_text(TextLink {
            tx: ttx,
            dropped: Arc::default(),
        })
        .with_focused(Arc::clone(&focused));
    let port = ch.port;
    let caret = |offset| NodeEvent::CaretMoved {
        node: key(1),
        offset,
        origin: gorca_model::CaretOrigin::Unknown,
    };
    port.push(NodeEvent::FocusChanged { node: key(1) });
    actor.pump(Instant::now());
    focused.publish(app());
    // Two caret events of the focused node land in one ingress batch (the app actor was
    // descheduled between them): the ingress keeps the newest (ADR-0001 R-2) and reports the
    // coalescing so a lost character echo can be told from a lost key (C1hs triage).
    port.push(caret(1));
    port.push(caret(2));
    let route = actor.pump(Instant::now());
    assert_eq!(route.events, 1);
    assert_eq!(route.coalesced, 1);
    match trx.try_recv() {
        Ok(TextMsg::Caret { offset, .. }) => assert_eq!(offset, 2),
        other => panic!("expected the newest caret, got {other:?}"),
    }
    assert!(trx.try_recv().is_err(), "the older caret was dropped");
}

/// A fake extension host: the hook answers by the text of an announcement.
#[derive(Debug)]
struct FakeExt;

#[derive(Debug)]
struct FakeApp;

impl crate::AppExt for FakeApp {
    fn on_event(&self, ev: &NodeEvent) -> crate::ExtVerdict {
        if let NodeEvent::Announcement { text, .. } = ev {
            match &**text {
                "suppress" => crate::ExtVerdict::Suppress,
                "rewrite" => crate::ExtVerdict::Replace(vec![gorca_model::Segment::new(
                    Arc::from("said instead"),
                    gorca_model::SegmentKind::Text,
                )]),
                "reevaluate" => crate::ExtVerdict::ReEvaluate,
                _ => crate::ExtVerdict::Pass,
            }
        } else if matches!(ev, NodeEvent::FocusChanged { .. }) {
            // Even a Suppress on focus must not break the actor's bookkeeping.
            crate::ExtVerdict::Suppress
        } else {
            crate::ExtVerdict::Pass
        }
    }

    fn present(
        &self,
        _snap: &crate::ExtNode,
        _ctx: crate::PresentContext,
        _epoch: u64,
    ) -> Option<Vec<gorca_model::Segment>> {
        None
    }

    fn command(&self, _ext: &str, _local: u32) {}
}

impl crate::ExtSource for FakeExt {
    fn attach(&self, _app: AppId, _info: &gorca_model::AppInfo) -> Option<Arc<dyn crate::AppExt>> {
        Some(Arc::new(FakeApp))
    }
    fn detach(&self, _app: AppId) {}
    fn for_app(&self, _app: AppId) -> Option<Arc<dyn crate::AppExt>> {
        None
    }
    fn set_sink(&self, _sink: Arc<dyn crate::ExtSink>) {}
}

fn announce(text: &str) -> NodeEvent {
    NodeEvent::Announcement {
        node: None,
        text: Arc::from(text),
        politeness: Politeness::Polite,
    }
}

#[test]
fn on_event_verdicts_decide_what_the_reader_hears() {
    let mut r = rig(IngressConfig::default());
    let actor = r.actor;
    r.actor = actor.with_ext(Arc::new(FakeExt));
    r.port
        .lifecycle(AppLifecycle::Appeared(shell_info()))
        .unwrap();
    r.port.push(announce("plain"));
    r.port.push(announce("suppress"));
    r.port.push(announce("rewrite"));
    r.port.push(announce("reevaluate"));
    let route = r.actor.pump(Instant::now());
    // `plain` and `reevaluate` are routed; `suppress` is dropped; `rewrite` is replaced by speech.
    assert_eq!(route.forwarded_to_background, 3);
    let mut got = Vec::new();
    while let Some(m) = r.inbox.poll() {
        got.push(m);
    }
    let texts: Vec<String> = got
        .iter()
        .filter_map(|m| {
            if let crate::reader::ReaderMsg::Background(b) = m {
                match b {
                    BackgroundMsg::Announcement { text, .. } => {
                        Some(format!("announcement:{text}"))
                    }
                    BackgroundMsg::ExtSay { ir, interrupt } => {
                        let text: Vec<&str> = ir
                            .fields
                            .iter()
                            .filter_map(|f| match &f.content {
                                gorca_present::Content::Text(t) => Some(&**t),
                                gorca_present::Content::Msg { .. }
                                | gorca_present::Content::Ext(_)
                                | gorca_present::Content::UnknownMsg(_)
                                | gorca_present::Content::Opaque { .. } => None,
                            })
                            .collect();
                        assert_eq!(ir.reason, gorca_present::Reason::Ext);
                        Some(format!("ext:{}:{interrupt}", text.join(" ")))
                    }
                    BackgroundMsg::Window(_)
                    | BackgroundMsg::Showing { .. }
                    | BackgroundMsg::LevelChanged { .. }
                    | BackgroundMsg::LevelRead { .. }
                    | BackgroundMsg::Notice { .. }
                    | BackgroundMsg::Battery { .. }
                    | BackgroundMsg::Clipboard(_)
                    | BackgroundMsg::ResyncNeeded(_)
                    | BackgroundMsg::ChooserEffects(_)
                    | BackgroundMsg::Representation(_)
                    | BackgroundMsg::PrivacyRevoked
                    | BackgroundMsg::ExperienceReset { .. } => None,
                }
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        texts,
        [
            "announcement:plain",
            "ext:said instead:false",
            "announcement:reevaluate"
        ]
    );
    assert!(r.actor.resync_needed(), "ReEvaluate asks for revalidation");
}

#[test]
fn a_suppress_verdict_on_focus_never_breaks_focus_routing() {
    let mut r = rig(IngressConfig::default());
    let actor = r.actor;
    r.actor = actor.with_ext(Arc::new(FakeExt));
    r.port
        .lifecycle(AppLifecycle::Appeared(shell_info()))
        .unwrap();
    r.port.push(NodeEvent::FocusChanged { node: key(7) });
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_focus_lane, 1);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::FocusChanged { node })) if node == key(7)
    ));
}

// ---- M4b: window activation and showing routes ----

fn showing(n: u64) -> NodeEvent {
    NodeEvent::PropertiesChanged {
        node: key(n),
        mask: PropMask::STATES | PropMask::SHOWING_NOW,
    }
}

fn alert_snap(n: u64) -> Arc<NodeSnapshot> {
    let mut s = (*snap(n)).clone();
    s.set_test_role(Role::Alert);
    Arc::new(s.with_test_record())
}

#[test]
fn window_activation_goes_to_the_focus_lane() {
    let mut r = rig(IngressConfig::default());
    r.port.push(NodeEvent::WindowEvent {
        node: key(4),
        kind: WindowKind::Activate,
    });
    let route = r.actor.pump(Instant::now());
    assert_eq!(route.forwarded_to_focus_lane, 1);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Focus(FocusLaneMsg::WindowActivated { window })) if window == key(4)
    ));
    r.port.push(NodeEvent::WindowEvent {
        node: key(4),
        kind: WindowKind::Deactivate,
    });
    r.actor.pump(Instant::now());
    assert!(r.inbox.poll().is_none(), "only an activation is spoken");
}

#[test]
fn the_shell_forwards_an_unknown_node_that_became_visible() {
    let mut r = rig(IngressConfig::default());
    r.port
        .lifecycle(AppLifecycle::Appeared(shell_info()))
        .unwrap();
    r.port.push(showing(7));
    let route = r.actor.pump(Instant::now());
    assert!(r.actor.profile().watch_showing);
    assert_eq!(route.forwarded_to_background, 1);
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Background(
            BackgroundMsg::Showing { node }
        )) if node == key(7)
    ));
}

#[test]
fn another_app_forwards_only_a_known_alert_that_became_visible() {
    let mut r = rig(IngressConfig::default());
    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![alert_snap(1), snap(2)],
            ..Default::default()
        })
        .unwrap();
    r.actor.pump(Instant::now());
    r.port.push(showing(1));
    r.port.push(showing(2));
    r.port.push(showing(3));
    let route = r.actor.pump(Instant::now());
    assert_eq!(
        route.forwarded_to_background, 1,
        "the alert only: a button is known, an unknown node of a non-Shell app is not asked about"
    );
    assert!(matches!(
        r.inbox.poll(),
        Some(crate::reader::ReaderMsg::Background(
            BackgroundMsg::Showing { node }
        )) if node == key(1)
    ));
    assert!(r.inbox.poll().is_none());
}

#[test]
fn a_flood_of_showing_events_is_bounded_and_never_asks_for_a_resync() {
    let mut r = rig(IngressConfig::default());
    r.port
        .lifecycle(AppLifecycle::Appeared(shell_info()))
        .unwrap();
    for n in 100..260 {
        r.port.push(showing(n));
    }
    let route = r.actor.pump(Instant::now());
    assert_eq!(
        route.forwarded_to_background,
        usize::try_from(SHOWING_BURST).unwrap()
    );
    assert_eq!(
        route.dropped_background, 0,
        "dropping a showing is not a loss"
    );
    assert!(!r.actor.resync_needed);
}

/// SF-7: Appeared publishes evidence and same_uid into the Directory and the opened app
/// scope; a terminal row fused later publishes `has_terminal`; a re-announcement (scope
/// reopen) carries `has_terminal` to the service and keeps the directory fact.
#[test]
fn app_actor_publishes_evidence_and_terminal_to_directory_and_scope() {
    use crate::directory::MirrorDirectory;
    use crate::plugin_port::PluginTier;
    use gorca_model::IdentityEvidence;
    let (service, _jobs, probe) =
        crate::plugin_port::testing::svc_full(false, false, PluginTier::TrustedThirdParty, None);
    let dir = Arc::new(MirrorDirectory::new());
    let mut r = rig_with_plugins(service, Arc::clone(&dir));
    let mut info = app_info("gedit", "gtk", Some("gedit"));
    *info.evidence = IdentityEvidence::Exe {
        name: Arc::from("gedit"),
        path: Arc::from("/usr/bin/gedit"),
    };
    info.same_uid = true;
    r.port
        .lifecycle(AppLifecycle::Appeared(info.clone()))
        .unwrap();
    r.actor.pump(Instant::now());
    {
        let opened = probe.opened.lock().unwrap();
        assert_eq!(opened.len(), 1, "app scope opened");
        let s = &opened[0];
        assert!(!s.doc);
        assert_eq!(s.app.as_ref(), "gedit");
        assert!(s.same_uid);
        assert!(!s.has_terminal);
        assert!(matches!(
            &s.evidence,
            IdentityEvidence::Exe { name, path }
                if name.as_ref() == "gedit" && path.as_ref() == "/usr/bin/gedit"
        ));
    }
    let published = dir.app_evidence(app());
    assert!(matches!(
        &published,
        IdentityEvidence::Exe { name, path }
            if name.as_ref() == "gedit" && path.as_ref() == "/usr/bin/gedit"
    ));
    assert!(dir.app_same_uid(app()));
    assert!(!dir.app_has_terminal(app()), "no terminal yet");

    r.port
        .push_snapshot(SnapshotBatch {
            nodes: vec![terminal_snap(1, "Terminal")],
            ..Default::default()
        })
        .unwrap();
    drain_fusion(&mut r);
    assert!(
        dir.app_has_terminal(app()),
        "terminal latch reaches the directory"
    );

    // Re-announce the same identity: the scope reopens and carries has_terminal.
    r.port
        .lifecycle(AppLifecycle::Appeared(info.clone()))
        .unwrap();
    r.actor.pump(Instant::now());
    {
        let opened = probe.opened.lock().unwrap();
        assert!(opened.len() >= 2, "scope reopened");
        assert!(
            opened.last().is_some_and(|s| s.has_terminal),
            "reopened scope sees the terminal latch"
        );
    }
    assert!(dir.app_has_terminal(app()), "directory fact is sticky");
}

/// R3-M1 (M2-2 residual, reviewer probe): a reply snapshot that does not carry `PARENT` (the
/// normal connector shape of a focus/LIGHT fetch whose mask omitted it before the fix) must not
/// erase the known snapshot parent, must not clear opacity under a fused `DocumentWeb`, and a
/// child arriving before its root without `PARENT` stays opaque (fail closed) until a
/// `PARENT`-carrying reply resolves an ordinary chrome ancestry.
#[test]
fn parent_absent_replies_keep_document_opacity_and_unresolved_children_opaque() {
    use crate::directory::MirrorDirectory;
    use crate::plugin_port::PluginTier;
    use gorca_connector_api::BackendReply;
    use gorca_mirror::fill::FillReqId;
    use gorca_model::sem::{Group, GroupMask, SemRole, SrcRecord};

    fn fused_snap(
        n: u64,
        parent: Option<u64>,
        have_parent: bool,
        role: SemRole,
        name: &str,
        class: Option<&str>,
        attrs: bool,
    ) -> Arc<NodeSnapshot> {
        let mut rec = SrcRecord::default();
        rec.sem.role = role;
        rec.name = Some(Arc::from(name));
        let mut known = GroupMask::EMPTY;
        known.set(Group::Role, true);
        known.set(Group::Name, true);
        rec.known = known;
        rec.class = class.map(Arc::from);
        let mut have = PropMask::PRESENT;
        if attrs {
            have |= PropMask::ATTRS;
        }
        if have_parent {
            have |= PropMask::PARENT;
        }
        Arc::new(
            NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_parent(parent.map(key))
                .with_have(have)
                .with_sem(gorca_model::NodeSem {
                    rec: Some(Arc::new(rec)),
                    entry: None,
                })
                .with_source(Role::Unknown, StateSet::empty()),
        )
    }

    struct Probe {
        jobs: Arc<std::sync::Mutex<u32>>,
    }
    fn rig_plugin() -> (Rig, Probe) {
        let (service, jobs, _p) = crate::plugin_port::testing::svc_full(
            false,
            false,
            PluginTier::TrustedThirdParty,
            None,
        );
        let dir = Arc::new(MirrorDirectory::new());
        let mut r = rig_with_plugins(service, dir);
        let mut info = app_info("firefox-esr", "gtk", Some("firefox-esr"));
        info.root = Some(key(1));
        r.port.lifecycle(AppLifecycle::Appeared(info)).unwrap();
        drain_fusion(&mut r);
        (r, Probe { jobs })
    }
    fn push(r: &mut Rig, nodes: Vec<Arc<NodeSnapshot>>) {
        r.port
            .push_snapshot(SnapshotBatch {
                nodes,
                ..Default::default()
            })
            .unwrap();
        drain_fusion(r);
    }
    fn reply(r: &mut Rig, s: Arc<NodeSnapshot>, seq: u64) {
        r.actor.on_fill_reply(
            FillReqId(seq),
            seq,
            Ok(BackendReply::Node(s)),
            Instant::now(),
        );
        drain_fusion(r);
    }
    fn jobs(p: &Probe) -> u32 {
        *p.jobs.lock().unwrap()
    }

    // Scenario A/B: an existing page row under a fused DocumentWeb keeps its opacity when a
    // focus/LIGHT-shaped reply (no PARENT, parent None) arrives, with or without ATTRS.
    for attrs in [true, false] {
        let (mut r, p) = rig_plugin();
        push(
            &mut r,
            vec![
                fused_snap(1, None, true, SemRole::Application, "Firefox", None, false),
                fused_snap(2, Some(1), true, SemRole::Window, "Win", None, false),
                fused_snap(3, Some(2), true, SemRole::DocumentWeb, "Page", None, false),
            ],
        );
        push(
            &mut r,
            vec![fused_snap(
                4,
                Some(3),
                true,
                SemRole::Button,
                "Row",
                Some("watch"),
                true,
            )],
        );
        assert_eq!(jobs(&p), 0, "row under DocumentWeb is opaque");
        reply(
            &mut r,
            fused_snap(
                4,
                None,
                false,
                SemRole::Button,
                "Row 2",
                if attrs { Some("watch") } else { None },
                attrs,
            ),
            10,
        );
        assert_eq!(
            jobs(&p),
            0,
            "a parent-absent reply (attrs={attrs}) must not clear opacity"
        );
    }

    // Scenario 2: child before root with no PARENT on the first reply stays opaque.
    let (mut r, p) = rig_plugin();
    push(
        &mut r,
        vec![fused_snap(
            1,
            None,
            true,
            SemRole::Application,
            "Firefox",
            None,
            false,
        )],
    );
    reply(
        &mut r,
        fused_snap(4, None, false, SemRole::Button, "Row", Some("watch"), true),
        10,
    );
    assert_eq!(jobs(&p), 0, "unresolved child fails closed");

    // Control: a PARENT-carrying reply resolving ordinary chrome ancestry makes it visible.
    let (mut r2, p2) = rig_plugin();
    push(
        &mut r2,
        vec![
            fused_snap(1, None, true, SemRole::Application, "App", None, false),
            fused_snap(2, Some(1), true, SemRole::Window, "Win", None, false),
        ],
    );
    reply(
        &mut r2,
        fused_snap(
            5,
            None,
            false,
            SemRole::Button,
            "Chrome",
            Some("watch"),
            true,
        ),
        10,
    );
    assert_eq!(jobs(&p2), 0, "without PARENT the chrome row is unresolved");
    reply(
        &mut r2,
        fused_snap(
            5,
            Some(2),
            true,
            SemRole::Button,
            "Chrome",
            Some("watch"),
            true,
        ),
        11,
    );
    assert_eq!(jobs(&p2), 1, "resolved chrome row derives");
    // A later parent-absent reply keeps the resolved ancestry (no re-opaque flip).
    reply(
        &mut r2,
        fused_snap(
            5,
            None,
            false,
            SemRole::Button,
            "Chrome 2",
            Some("watch"),
            true,
        ),
        12,
    );
    assert_eq!(
        jobs(&p2),
        2,
        "known parent survives the parent-absent refresh"
    );
}

#[test]
fn x5_latch_notifies_open_documents_and_revokes_representation_cache() {
    let rt = crate::representation::RepresentationRuntime::cache_only(false, false);
    let epoch_before = rt.epoch();
    let docs = Arc::new(crate::doc_actor::DocDirectory::new());
    let (ctl_tx, mut ctl_rx) = mpsc::channel(4);
    let (ev_tx, _ev_rx) = mpsc::channel(4);
    let (_doc_writer, doc_read) = gorca_doc::web::channel_from(gorca_doc::web::WebDoc::new(3));
    docs.insert(crate::doc_actor::DocHandle {
        doc: gorca_model::DocId(1),
        app: app(),
        root: key(1),
        engine: gorca_model::WebEngine::None,
        read: doc_read,
        ctl: ctl_tx,
        events: ev_tx,
        orphans: Arc::new(crate::doc_actor::repair::Orphans::default()),
        repair_flag: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        timeline: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    });
    let (hub_tx, _hub_rx) = crate::doc_registry::hub_channel();
    let ch = app_channel(app(), IngressConfig::default());
    let (writer, read) = mirror();
    let (tx, mut inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let mut actor = AppActor::new(app(), writer, ch.ingress, ch.control, links)
        .with_settings(Arc::new(arc_swap::ArcSwap::from_pointee(
            gorca_config::Settings::default(),
        )))
        .with_representation(rt.clone())
        .with_web(WebLink {
            hub: hub_tx,
            join: Arc::new(crate::doc_actor::WebJoin::new()),
            docs,
        });
    actor.mark_sensitive();
    assert_eq!(rt.epoch().0, epoch_before.0 + 1);
    assert!(matches!(
        ctl_rx.try_recv(),
        Ok(crate::doc_actor::DocCtl::SensitiveChanged)
    ));
    assert!(matches!(
        inbox.poll(),
        Some(crate::reader::ReaderMsg::Background(
            BackgroundMsg::PrivacyRevoked
        ))
    ));
    assert!(matches!(read.get(key(1)), Lookup::Miss));
}
