#![allow(clippy::unwrap_used, clippy::expect_used)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! The app actor's fusion writer (M22a-C1b): records become registers, fused entries are attached
//! to the mirror's snapshots, legacy agreement is counted, and none of it is on the event path.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_ingress::IngressConfig;
use gorca_mirror::MirrorRead;
use gorca_model::sem::{Avail, Check, Group, GroupMask, SemFlags, SemRole, Semantics, SrcRecord};
use gorca_model::{
    Freshness, NodeEvent, NodeSem, NodeSnapshot, PropMask, Role, SemTables, SnapshotBatch, StateSet,
};

use super::{Rig, key, rig};
use crate::app_actor::fuse::{FuseWriter, writes_of};

/// A record as the normaliser makes it for a plain, enabled button named `name`.
fn button_rec(name: &str) -> SrcRecord {
    let mut known = GroupMask::EMPTY;
    for g in [
        Group::Role,
        Group::Name,
        Group::Description,
        Group::Check,
        Group::Press,
        Group::Expand,
        Group::Select,
        Group::Avail,
        Group::Invalid,
    ] {
        known.set(g, true);
    }
    SrcRecord {
        sem: Semantics {
            role: SemRole::Button,
            avail: Avail::Enabled,
            ..Semantics::default()
        },
        name: (!name.is_empty()).then(|| Arc::from(name)),
        known,
        raw_role: 43,
        ..SrcRecord::default()
    }
}

/// A snapshot whose legacy fields agree with `button_rec(name)`.
fn snap_of(n: u64, parent: Option<u64>, name: &str) -> Arc<NodeSnapshot> {
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name((!name.is_empty()).then(|| Arc::from(name)))
            .with_parent(parent.map(key))
            .with_have(
                PropMask::ROLE
                    | PropMask::STATES
                    | PropMask::NAME
                    | PropMask::DESCRIPTION
                    | PropMask::PARENT,
            )
            .with_sem(NodeSem {
                rec: Some(Arc::new(button_rec(name))),
                entry: None,
            })
            .with_source(Role::Button, StateSet::ENABLED | StateSet::SHOWING),
    )
}

fn push(r: &mut Rig, nodes: Vec<Arc<NodeSnapshot>>) {
    r.port
        .push_snapshot(SnapshotBatch {
            nodes,
            ..Default::default()
        })
        .unwrap();
}

/// Pump until the writer has nothing left (bounded: a loop that never ends fails the test).
fn drain(r: &mut Rig) {
    for _ in 0..10_000 {
        r.actor.pump(Instant::now());
        if r.actor.fuse_work_left() == 0 {
            return;
        }
    }
    panic!("the fusion writer did not drain");
}

#[test]
fn a_record_is_fused_and_its_entry_replaces_the_record_on_the_mirror_snapshot() {
    let mut r = rig(IngressConfig::default());
    push(&mut r, vec![snap_of(1, None, "OK")]);
    drain(&mut r);
    let s = r.read.get(key(1)).hit().unwrap();
    assert!(s.sem().rec.is_none(), "the record is dropped once fused");
    let e = s.sem().entry.as_ref().expect("fused entry attached");
    assert_eq!(e.sem.role, SemRole::Button);
    assert_eq!(e.name.as_deref(), Some("OK"));
    assert_eq!(e.sem.avail, Avail::Enabled);
    assert_eq!(e.sem.check, Check::NotCheckable);
    let st = r.actor.fuse_stats();
    assert_eq!((st.queued, st.applied, st.attached), (1, 1, 1));
}

#[test]
fn a_snapshot_without_a_record_is_left_alone() {
    let mut r = rig(IngressConfig::default());
    let mut s = (*snap_of(1, None, "x")).clone();
    s.set_sem(NodeSem::NONE);
    push(&mut r, vec![Arc::new(s)]);
    drain(&mut r);
    let got = r.read.get(key(1)).hit().unwrap();
    assert!(got.sem().rec.is_none() && got.sem().entry.is_none());
    assert_eq!(r.actor.fuse_stats().queued, 0);
}

#[test]
fn a_newer_observation_wins_and_a_late_older_one_does_not_overwrite_it() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    let new = snap_of(1, None, "new");
    let old = snap_of(1, None, "old");
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&new)]),
        gorca_mirror::ApplyOrigin::Reply { issued_at: 9 },
    );
    w.enqueue([&new], 9);
    // A late reply, issued before: its record is older than what the registers hold.
    w.enqueue([&old], 3);
    while w.step(&mut mirror, Duration::from_millis(5)) {}
    let e = read.get(key(1)).hit().unwrap().sem().entry.clone().unwrap();
    assert_eq!(e.name.as_deref(), Some("new"));
    assert_eq!(w.entry_of(key(1)).unwrap().name.as_deref(), Some("new"));
}

#[test]
fn an_entry_fused_from_a_replaced_snapshot_is_not_attached_to_the_new_one() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    let first = snap_of(1, None, "first");
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&first)]),
        gorca_mirror::ApplyOrigin::Reply { issued_at: 1 },
    );
    w.enqueue([&first], 1);
    // The mirror takes a newer snapshot (another record) before the writer ran.
    let second = snap_of(1, None, "second");
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&second)]),
        gorca_mirror::ApplyOrigin::Reply { issued_at: 2 },
    );
    w.enqueue([&second], 2);
    while w.step(&mut mirror, Duration::from_millis(5)) {}
    let s = read.get(key(1)).hit().unwrap();
    assert_eq!(s.name().as_deref(), Some("second"));
    assert_eq!(
        s.sem().entry.as_ref().and_then(|e| e.name.as_deref()),
        Some("second"),
        "the entry of the first record must not stick to the second snapshot"
    );
    assert!(w.stats().view().attach_missed >= 1);
}

#[test]
fn a_removed_node_leaves_the_engine() {
    let mut r = rig(IngressConfig::default());
    push(
        &mut r,
        vec![snap_of(1, None, "root"), snap_of(2, Some(1), "child")],
    );
    drain(&mut r);
    assert_eq!(r.actor.fuse_nodes(), 2);
    r.port.push(NodeEvent::NodeRemoved { node: key(1) });
    r.actor.pump(Instant::now());
    assert_eq!(r.actor.fuse_nodes(), 0, "the subtree leaves with its root");
}

#[test]
fn a_big_batch_is_fused_in_bounded_steps_focus_chain_first() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    let nodes: Vec<_> = (1..=400u64)
        .map(|n| snap_of(n, (n > 1).then_some(1), "x"))
        .collect();
    mirror.apply(
        SnapshotBatch::new(nodes.clone()),
        gorca_mirror::ApplyOrigin::Reply { issued_at: 1 },
    );
    w.enqueue(nodes.iter(), 1);
    w.set_focus(Some(key(3)));
    // A zero budget still does a bounded slice of work and leaves the rest.
    assert!(w.step(&mut mirror, Duration::ZERO));
    let attached = w.stats().view().attached;
    assert!(
        attached < 400,
        "one step must not do everything: {attached}"
    );
    let focused = read.get(key(3)).hit().unwrap();
    assert!(
        focused.sem().entry.is_some(),
        "the focused node is fused in the first step"
    );
    while w.step(&mut mirror, Duration::from_millis(2)) {}
    assert_eq!(w.stats().view().attached, 400);
}

#[test]
fn a_flood_of_snapshots_drops_the_oldest_and_counts_it() {
    let mut w = FuseWriter::new(None);
    let nodes: Vec<_> = (1..=9000u64).map(|n| snap_of(n, None, "x")).collect();
    w.enqueue(nodes.iter(), 1);
    let v = w.stats().view();
    assert_eq!(v.queued, 9000);
    assert_eq!(v.dropped, 9000 - 8192);
}

#[test]
fn the_engine_is_rebuilt_not_grown_past_what_the_mirror_can_hold() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, _read) = gorca_mirror::mirror();
    let cap = gorca_mirror::limits::MAX_MIRROR_NODES + 4096;
    let mut n = 0u64;
    while w.node_count() < cap {
        let batch: Vec<_> = (0..8000u64)
            .map(|i| snap_of(n + i + 1, None, "x"))
            .collect();
        n += 8000;
        w.enqueue(batch.iter(), 1);
        while w.step(&mut mirror, Duration::from_millis(50)) {}
        if n > 3 * cap as u64 {
            break;
        }
    }
    // One more step notices the cap and starts over.
    let more = snap_of(n + 1, None, "x");
    w.enqueue([&more], 1);
    w.step(&mut mirror, Duration::from_millis(50));
    assert!(w.stats().view().resets >= 1);
    assert!(w.node_count() < cap);
}

#[test]
fn profile_tables_load_and_a_quirk_row_changes_the_fused_name_only() {
    let tables = SemTables {
        name: "test",
        quirks: r#"
[[rule]]
id = 1
name = "t.marker"
roles = ["button"]
action = "strip-name-prefix"
prefixes = ["• "]
"#,
        pi: "[pi]\ndefault = [\"p0\", \"p1\"]\n",
        inexpressible: "",
    };
    let mut w = FuseWriter::new(Some(tables));
    let (mut mirror, read) = gorca_mirror::mirror();
    let s = snap_of(1, None, "• Alpha");
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&s)]),
        gorca_mirror::ApplyOrigin::Reply { issued_at: 1 },
    );
    w.enqueue([&s], 1);
    while w.step(&mut mirror, Duration::from_millis(5)) {}
    let got = read.get(key(1)).hit().unwrap();
    assert_eq!(
        got.name().as_deref(),
        Some("• Alpha"),
        "legacy name untouched"
    );
    assert_eq!(
        got.sem().entry.as_ref().and_then(|e| e.name.as_deref()),
        Some("Alpha")
    );
}

#[test]
fn unknown_groups_never_overwrite_an_earlier_observation() {
    // First a full record, then a cache-item-like one that knows only role, name and state.
    let full = snap_of(1, None, "OK");
    let mut partial_rec = button_rec("OK");
    partial_rec.known = GroupMask::EMPTY;
    partial_rec.known.set(Group::Role, true);
    partial_rec.known.set(Group::Name, true);
    let rec_group_count = writes_of(&partial_rec).count();
    assert_eq!(rec_group_count, 2, "only known groups are written");
    let mut w = FuseWriter::new(None);
    let (mut mirror, _read) = gorca_mirror::mirror();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&full)]),
        gorca_mirror::ApplyOrigin::Reply { issued_at: 1 },
    );
    w.enqueue([&full], 1);
    let mut p = (*snap_of(1, None, "OK")).clone();
    p.set_sem(NodeSem {
        rec: Some(Arc::new(partial_rec)),
        entry: None,
    });
    let p = Arc::new(p);
    w.enqueue([&p], 2);
    while w.step(&mut mirror, Duration::from_millis(5)) {}
    let e = w.entry_of(key(1)).unwrap();
    assert_eq!(
        e.sem.avail,
        Avail::Enabled,
        "the earlier avail register stays"
    );
}

#[test]
fn the_pump_stays_cheap_when_there_is_nothing_to_fuse() {
    let mut r = rig(IngressConfig::default());
    push(&mut r, vec![snap_of(1, None, "OK")]);
    drain(&mut r);
    assert!(
        r.actor.next_wake().is_none(),
        "no timer is armed for an idle writer"
    );
    let t = Instant::now();
    for _ in 0..1000 {
        r.actor.pump(Instant::now());
    }
    // 1000 idle pumps: far below a millisecond each (generous bound for a loaded host).
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}

#[test]
fn what_the_writer_holds_is_capped_in_bytes_not_only_in_nodes() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, _read) = gorca_mirror::mirror();
    // 400 snapshots with 1 MiB names: 400 MiB if held, far below the node-count caps.
    for n in 1..=400u64 {
        let name = "x".repeat(1 << 20);
        let s = snap_of(n, None, &name);
        w.enqueue([&s], 1);
        let (q, a, e) = w.held_bytes();
        assert!(
            q <= 32 << 20 && a <= 32 << 20 && e <= 96 << 20,
            "{q} {a} {e}"
        );
    }
    assert!(w.stats().view().dropped > 300);
    while w.step(&mut mirror, Duration::from_millis(50)) {
        let (q, a, e) = w.held_bytes();
        assert!(
            q <= 32 << 20 && a <= 32 << 20 && e <= 96 << 20,
            "{q} {a} {e}"
        );
    }
}

/// A snapshot with an arbitrary fused-source record (role, flags and name).
fn snap_custom(
    n: u64,
    parent: Option<u64>,
    role: SemRole,
    flags: SemFlags,
    name: &str,
) -> Arc<NodeSnapshot> {
    let mut known = GroupMask::EMPTY;
    for g in [Group::Role, Group::Name, Group::Flags] {
        known.set(g, true);
    }
    let rec = SrcRecord {
        sem: Semantics {
            role,
            avail: Avail::Enabled,
            flags,
            ..Semantics::default()
        },
        name: (!name.is_empty()).then(|| Arc::from(name)),
        known,
        ..SrcRecord::default()
    };
    let legacy = gorca_model::testing::legacy_role(role);
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name((!name.is_empty()).then(|| Arc::from(name)))
            .with_parent(parent.map(key))
            .with_have(PropMask::ROLE | PropMask::STATES | PropMask::NAME | PropMask::PARENT)
            .with_sem(NodeSem {
                rec: Some(Arc::new(rec)),
                entry: None,
            })
            .with_source(legacy, StateSet::ENABLED | StateSet::SHOWING),
    )
}

/// Apply `snaps` to the mirror and queue them, like a reply issued at `at`.
fn feed(
    w: &mut FuseWriter,
    mirror: &mut gorca_mirror::MirrorWriter,
    at: u64,
    snaps: &[Arc<NodeSnapshot>],
) {
    mirror.apply(
        SnapshotBatch::new(snaps.to_vec()),
        gorca_mirror::ApplyOrigin::Reply { issued_at: at },
    );
    w.enqueue(snaps, at);
    while w.step(mirror, Duration::from_millis(20)) {}
}

fn entry_name(read: &impl MirrorRead, n: u64) -> Option<String> {
    read.get(key(n)).hit().and_then(|s| {
        s.sem()
            .entry
            .as_ref()
            .and_then(|e| e.name.as_deref().map(str::to_owned))
    })
}

#[test]
fn children_that_arrive_before_their_parent_are_adopted_for_the_content_name() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    // Replies in the order the application answered: the children first.
    feed(
        &mut w,
        &mut mirror,
        1,
        &[snap_of(2, Some(1), "Save"), snap_of(3, Some(1), "all")],
    );
    assert_eq!(entry_name(&read, 2).as_deref(), Some("Save"));
    // The parent, nameless, arrives later: it takes its name from the children it already has.
    feed(&mut w, &mut mirror, 2, &[snap_of(1, None, "")]);
    assert_eq!(entry_name(&read, 1).as_deref(), Some("Save all"));
    assert_eq!(w.node_count(), 3);
}

#[test]
fn a_parent_entry_follows_children_that_arrive_after_it() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    feed(&mut w, &mut mirror, 1, &[snap_of(1, None, "")]);
    assert_eq!(entry_name(&read, 1), None);
    let before = w.stats().view().refreshed;
    // A child shows up: the parent snapshot is unchanged, its entry is re-fused and replaced.
    feed(&mut w, &mut mirror, 2, &[snap_of(2, Some(1), "Menu")]);
    assert_eq!(entry_name(&read, 1).as_deref(), Some("Menu"));
    assert!(w.stats().view().refreshed > before);
}

#[test]
fn a_property_event_marks_the_entry_stale_and_a_newer_reply_makes_it_fresh() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    let issued = mirror.seq();
    feed(&mut w, &mut mirror, issued, &[snap_of(1, None, "OK")]);
    let fresh = read.get(key(1)).hit().unwrap().sem().entry.clone().unwrap();
    assert!(!fresh.stale.has(Group::Name));
    // The event: the mirror marks the snapshot, the writer the registers (same sequence).
    mirror.invalidate(key(1), PropMask::NAME, Instant::now());
    w.invalidate(key(1), mirror.seq(), PropMask::NAME);
    while w.step(&mut mirror, Duration::from_millis(20)) {}
    let e = read.get(key(1)).hit().unwrap().sem().entry.clone().unwrap();
    assert!(e.stale.has(Group::Name), "the entry no longer reads fresh");
    // A reply issued before the invalidation cannot make it fresh again.
    feed(&mut w, &mut mirror, issued, &[snap_of(1, None, "OK")]);
    let e = read.get(key(1)).hit().unwrap().sem().entry.clone().unwrap();
    assert!(e.stale.has(Group::Name));
    // The re-read, issued after it, does.
    let at = mirror.seq();
    feed(&mut w, &mut mirror, at, &[snap_of(1, None, "Done")]);
    let e = read.get(key(1)).hit().unwrap().sem().entry.clone().unwrap();
    assert_eq!(e.name.as_deref(), Some("Done"));
    assert!(!e.stale.has(Group::Name));
}

#[test]
fn a_whole_application_invalidation_marks_every_node_in_bounded_steps() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    let snaps: Vec<_> = (1..=1200u64).map(|n| snap_of(n, None, "x")).collect();
    for chunk in snaps.chunks(256) {
        let at = mirror.seq();
        feed(&mut w, &mut mirror, at, chunk);
    }
    mirror.invalidate_all(Instant::now());
    w.invalidate_all(mirror.seq());
    // One step handles a bounded part of the sweep, not all of it.
    w.step(&mut mirror, Duration::from_micros(50));
    assert!(w.work_left() > 0, "the sweep is spread over steps");
    while w.step(&mut mirror, Duration::from_millis(20)) {}
    let stale = (1..=1200u64)
        .filter(|n| {
            read.get(key(*n))
                .hit()
                .and_then(|s| s.sem().entry.as_ref().map(|e| e.stale.has(Group::Name)))
                .unwrap_or(false)
        })
        .count();
    assert_eq!(stale, 1200);
}

#[test]
fn x6_modal_dialog_with_a_password_is_secret_across_its_subtree_in_app_fusion() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    let snaps = vec![
        snap_custom(1, None, SemRole::Dialog, SemFlags::MODAL, "Unlock"),
        snap_custom(
            2,
            Some(1),
            SemRole::Heading,
            SemFlags::empty(),
            "Enter password",
        ),
        snap_custom(
            3,
            Some(1),
            SemRole::PasswordBox,
            SemFlags::empty(),
            "Password",
        ),
        snap_custom(
            4,
            Some(1),
            SemRole::StaticText,
            SemFlags::empty(),
            "modal-canary",
        ),
        snap_custom(
            5,
            None,
            SemRole::StaticText,
            SemFlags::empty(),
            "outside-visible",
        ),
        snap_custom(6, None, SemRole::Dialog, SemFlags::empty(), "Palette"),
        snap_custom(
            7,
            Some(6),
            SemRole::PasswordBox,
            SemFlags::empty(),
            "Search",
        ),
        snap_custom(
            8,
            Some(6),
            SemRole::StaticText,
            SemFlags::empty(),
            "palette-visible",
        ),
    ];
    feed(&mut w, &mut mirror, 1, &snaps);
    for n in 1..=4 {
        let s = read.get(key(n)).hit().expect("node");
        assert!(s.is_sensitive(), "node {n} must be secret");
        assert!(
            s.sem()
                .entry
                .as_ref()
                .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET)),
            "node {n} entry must carry SECRET"
        );
    }
    for n in [5, 6, 8] {
        let s = read.get(key(n)).hit().expect("node");
        assert!(!s.is_sensitive(), "node {n} must stay visible");
        assert!(
            s.sem()
                .entry
                .as_ref()
                .is_none_or(|e| !e.sem.flags.contains(SemFlags::SECRET)),
            "node {n} entry must not carry SECRET"
        );
    }
    let password = read.get(key(7)).hit().expect("password");
    assert!(
        password.is_sensitive(),
        "the non-modal dialog password stays secret"
    );
    assert!(
        w.take_x6_marked(),
        "X-6 marking must be reported for representation invalidation"
    );
    assert!(!w.take_x6_marked(), "the marker is taken once");
}

#[test]
fn x6_mark_revokes_representation_cache_and_notifies_reader() {
    use crate::app_actor::{AppActor, ReaderLinks};
    use crate::reader::{BackgroundMsg, ReaderMsg, reader_channels};
    use gorca_connector_api::app_channel;

    let rt = crate::representation::RepresentationRuntime::cache_only(false, false);
    let epoch_before = rt.epoch();
    let ch = app_channel(key(1).app, IngressConfig::default());
    let (writer, _read) = gorca_mirror::mirror();
    let (tx, mut inbox) = reader_channels();
    let links = ReaderLinks {
        focus: tx.focus,
        background: tx.background,
    };
    let mut actor = AppActor::new(key(1).app, writer, ch.ingress, ch.control, links)
        .with_representation(rt.clone());
    let snaps = vec![
        snap_custom(1, None, SemRole::Dialog, SemFlags::MODAL, "Unlock"),
        snap_custom(
            2,
            Some(1),
            SemRole::PasswordBox,
            SemFlags::empty(),
            "Password",
        ),
        snap_custom(3, Some(1), SemRole::StaticText, SemFlags::empty(), "canary"),
    ];
    ch.port
        .push_snapshot(SnapshotBatch {
            nodes: snaps,
            ..Default::default()
        })
        .unwrap();
    for _ in 0..10_000 {
        actor.pump(Instant::now());
        if actor.fuse_work_left() == 0 {
            break;
        }
    }
    let mut revoked = false;
    while let Some(msg) = inbox.poll() {
        if matches!(msg, ReaderMsg::Background(BackgroundMsg::PrivacyRevoked)) {
            revoked = true;
        }
    }
    assert!(revoked, "the X-6 mark must notify the Reader");
    // The fuse step budget is a wall-clock slice (200 µs): on a slow/loaded runner the marked
    // subtree can be published over two steps, and `take_x6_marked` intentionally reports the
    // mark again while entries remain pending, so one mark may bump the privacy epoch more than
    // once. Assert that the epoch advanced, not that it advanced by exactly one.
    assert!(
        rt.epoch().0 > epoch_before.0,
        "the X-6 mark must advance the privacy epoch (before {}, after {})",
        epoch_before.0,
        rt.epoch().0
    );
}

#[test]
fn x5_force_secret_marks_every_fused_record_even_without_snapshot_clones() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    w.set_force_secret(true);
    let snaps = vec![
        snap_custom(1, None, SemRole::DocumentWeb, SemFlags::empty(), "Vault"),
        snap_custom(
            2,
            Some(1),
            SemRole::StaticText,
            SemFlags::empty(),
            "x5-canary",
        ),
    ];
    feed(&mut w, &mut mirror, 1, &snaps);
    for n in 1..=2 {
        let s = read.get(key(n)).hit().expect("node");
        assert!(s.is_sensitive(), "node {n} must be secret");
        assert!(
            s.sem()
                .entry
                .as_ref()
                .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET)),
            "node {n} entry must carry SECRET"
        );
    }
}

/// The recorded GNOME Shell 48 prompt shapes (`docs/reports/m4b-shell-probe-logs/run6`): the
/// polkit dialog is a role `Dialog` with no `modal` state, and the lock prompt is a role `Window`
/// nested under the Shell's main stage window. Both contain a `password-text` child.
fn shell_prompt_fixture() -> Vec<Arc<NodeSnapshot>> {
    vec![
        snap_custom(1, None, SemRole::Window, SemFlags::empty(), "Main stage"),
        snap_custom(2, Some(1), SemRole::Window, SemFlags::empty(), "Unlock"),
        snap_custom(
            3,
            Some(2),
            SemRole::StaticText,
            SemFlags::empty(),
            "Click or press a key to unlock",
        ),
        snap_custom(
            4,
            Some(2),
            SemRole::PasswordBox,
            SemFlags::empty(),
            "Password",
        ),
        snap_custom(
            5,
            Some(2),
            SemRole::StaticText,
            SemFlags::empty(),
            "lock-error-canary",
        ),
        snap_custom(
            6,
            Some(1),
            SemRole::StaticText,
            SemFlags::empty(),
            "top-bar-visible",
        ),
        snap_custom(
            7,
            None,
            SemRole::Dialog,
            SemFlags::empty(),
            "Authentication Required",
        ),
        snap_custom(
            8,
            Some(7),
            SemRole::StaticText,
            SemFlags::empty(),
            "polkit-canary",
        ),
        snap_custom(
            9,
            Some(7),
            SemRole::PasswordBox,
            SemFlags::empty(),
            "Password",
        ),
        snap_custom(10, Some(7), SemRole::Button, SemFlags::empty(), "Cancel"),
        snap_custom(11, None, SemRole::Dialog, SemFlags::empty(), "Volume"),
        snap_custom(
            12,
            Some(11),
            SemRole::StaticText,
            SemFlags::empty(),
            "volume-dialog-visible",
        ),
        snap_custom(
            13,
            None,
            SemRole::Window,
            SemFlags::empty(),
            "Ordinary window",
        ),
        snap_custom(
            14,
            Some(13),
            SemRole::PasswordBox,
            SemFlags::empty(),
            "Password",
        ),
        snap_custom(
            15,
            Some(13),
            SemRole::StaticText,
            SemFlags::empty(),
            "ordinary-window-visible",
        ),
        snap_custom(
            16,
            None,
            SemRole::StaticText,
            SemFlags::empty(),
            "outside-visible",
        ),
    ]
}

#[test]
fn x6_verified_shell_recognises_polkit_dialog_and_nested_lock_window_without_modal() {
    let mut w = FuseWriter::new(None);
    w.set_shell_prompt(true);
    let (mut mirror, read) = gorca_mirror::mirror();
    feed(&mut w, &mut mirror, 1, &shell_prompt_fixture());
    // Polkit dialog (7-10) and the nested lock window (2-5) are prompt subtrees.
    for n in [2, 3, 4, 5, 7, 8, 9, 10] {
        let s = read.get(key(n)).hit().expect("node");
        assert!(s.is_sensitive(), "shell prompt node {n} must be secret");
        assert!(
            s.sem()
                .entry
                .as_ref()
                .is_some_and(|e| e.sem.flags.contains(SemFlags::SECRET)),
            "shell prompt node {n} entry must carry SECRET"
        );
    }
    // The outer Shell window, its visible sibling, a passwordless Shell dialog and an ordinary
    // outer window are never prompt roots; the password field itself still stays secret.
    for n in [1, 6, 11, 12, 13, 15, 16] {
        let s = read.get(key(n)).hit().expect("node");
        assert!(!s.is_sensitive(), "node {n} must stay visible");
    }
    assert!(
        read.get(key(14)).hit().expect("password").is_sensitive(),
        "the password field itself is always secret"
    );
}

#[test]
fn x6_shell_prompts_do_not_broaden_ordinary_applications() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    feed(&mut w, &mut mirror, 1, &shell_prompt_fixture());
    for n in [1, 2, 3, 5, 6, 7, 8, 10, 11, 12, 13, 15, 16] {
        let s = read.get(key(n)).hit().expect("node");
        assert!(
            !s.is_sensitive(),
            "without the verified Shell flag node {n} must stay visible"
        );
    }
    for n in [4, 9, 14] {
        assert!(
            read.get(key(n)).hit().expect("password").is_sensitive(),
            "password node {n} stays secret"
        );
    }
}

#[test]
fn x6_shell_flag_arriving_after_the_tree_rechecks_existing_nodes() {
    let mut w = FuseWriter::new(None);
    let (mut mirror, read) = gorca_mirror::mirror();
    feed(&mut w, &mut mirror, 1, &shell_prompt_fixture());
    assert!(
        !read.get(key(7)).hit().expect("dialog").is_sensitive(),
        "before the Shell is verified the polkit dialog is not a prompt root"
    );
    w.set_shell_prompt(true);
    while w.step(&mut mirror, Duration::from_millis(20)) {}
    for n in [2, 3, 4, 5, 7, 8, 9, 10] {
        assert!(
            read.get(key(n)).hit().expect("node").is_sensitive(),
            "after the Shell is verified node {n} must be secret"
        );
    }
    assert!(
        !read.get(key(1)).hit().expect("outer window").is_sensitive(),
        "the outer Shell window remains visible"
    );
    assert!(
        w.take_x6_marked(),
        "the shell-prompt recheck reports its X-6 mark"
    );
}

/// A row snapshot for the R3-S1 tests with explicit attribute-derived fields and `have` bits.
#[allow(clippy::too_many_arguments)]
fn row_snap(
    n: u64,
    parent: Option<u64>,
    name: &str,
    class: Option<&str>,
    dom_id: Option<&str>,
    have: PropMask,
) -> Arc<NodeSnapshot> {
    let mut rec = SrcRecord::default();
    rec.sem.role = SemRole::Button;
    rec.name = Some(Arc::from(name));
    let mut known = GroupMask::EMPTY;
    known.set(Group::Role, true);
    known.set(Group::Name, true);
    rec.known = known;
    rec.class = class.map(Arc::from);
    rec.dom_id = dom_id.map(Arc::from);
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from(name)))
            .with_parent(parent.map(key))
            .with_have(have | PropMask::PARENT)
            .with_sem(NodeSem {
                rec: Some(Arc::new(rec)),
                entry: None,
            })
            .with_source(Role::Unknown, StateSet::empty()),
    )
}

/// R3-S1: an `ATTRS` invalidation drops the preserved class/dom_id, so the next partial LIGHT
/// reply cannot re-attach a stale class watch; a full reply with the new class re-attaches it.
#[test]
fn invalidation_drops_stale_class_and_dom_id_until_a_full_reply_returns() {
    use crate::plugin_port::PluginTier;
    use crate::plugin_port::testing::svc_accessible_id;
    use gorca_mirror::ApplyOrigin;

    let (service, jobs, _probe) = svc_accessible_id("ticket-1", PluginTier::TrustedThirdParty);
    let (mut mirror, _read) = gorca_mirror::mirror();
    let mut w = FuseWriter::with_app(key(1).app, None);
    w.set_plugins(
        service,
        crate::plugin_port::ScopeSpec {
            app: Arc::from("someapp"),
            ..crate::plugin_port::ScopeSpec::default()
        },
    );
    let root = snap_of(1, None, "root");
    let full = row_snap(
        2,
        Some(1),
        "Ticket",
        Some("watch"),
        Some("ticket-1"),
        PropMask::PRESENT | PropMask::ATTRS,
    );
    let at1 = mirror.next_seq();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&root), Arc::clone(&full)]),
        ApplyOrigin::Reply { issued_at: at1 },
    );
    w.enqueue(&[root, full], at1);
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    let first = *jobs.lock().unwrap();
    assert!(first >= 1, "accessible-id watch derived");
    let before = w.plugin_row_of(key(2)).expect("row");
    assert_eq!(before.class.as_deref(), Some("watch"));
    assert_eq!(before.dom_id.as_deref(), Some("ticket-1"));

    // An ATTRS property event: the mirror and the writer both drop the attribute fields.
    mirror.invalidate(key(2), PropMask::ATTRS, Instant::now());
    w.invalidate(key(2), mirror.seq(), PropMask::ATTRS);
    let light = row_snap(2, Some(1), "Ticket 2", None, None, PropMask::PRESENT);
    let at2 = mirror.next_seq();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&light)]),
        ApplyOrigin::Reply { issued_at: at2 },
    );
    w.enqueue(&[light], at2);
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    let after = w.plugin_row_of(key(2)).expect("row");
    assert_eq!(after.name.as_deref(), Some("Ticket 2"));
    assert!(after.class.is_none(), "stale class not restored");
    assert!(after.dom_id.is_none(), "stale dom_id not restored");
    assert_eq!(*jobs.lock().unwrap(), first, "watch is gone, no new job");

    // A full reply with the new class/dom_id attaches the watch again.
    let full2 = row_snap(
        2,
        Some(1),
        "Ticket 3",
        Some("watch"),
        Some("ticket-1"),
        PropMask::PRESENT | PropMask::ATTRS,
    );
    let at3 = mirror.next_seq();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&full2)]),
        ApplyOrigin::Reply { issued_at: at3 },
    );
    w.enqueue(&[full2], at3);
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    assert_eq!(
        *jobs.lock().unwrap(),
        first + 1,
        "re-attached watch derives"
    );
}

/// R3-S1: a reply that successfully read `AccessibleId` (even empty) clears `dom_id` while
/// keeping the class; a reply without the `ACCESSIBLE_ID` bit (timeout/unsupported) keeps it.
#[test]
fn accessible_id_read_clears_dom_id_and_absent_read_preserves_it() {
    use crate::plugin_port::PluginTier;
    use crate::plugin_port::testing::svc_accessible_id;
    use gorca_mirror::ApplyOrigin;

    let (service, jobs, _probe) = svc_accessible_id("ticket-1", PluginTier::TrustedThirdParty);
    let (mut mirror, _read) = gorca_mirror::mirror();
    let mut w = FuseWriter::with_app(key(1).app, None);
    w.set_plugins(
        service,
        crate::plugin_port::ScopeSpec {
            app: Arc::from("someapp"),
            ..crate::plugin_port::ScopeSpec::default()
        },
    );
    let root = snap_of(1, None, "root");
    let full = row_snap(
        2,
        Some(1),
        "Ticket",
        Some("row"),
        Some("ticket-1"),
        PropMask::PRESENT | PropMask::ATTRS,
    );
    let at1 = mirror.next_seq();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&root), Arc::clone(&full)]),
        ApplyOrigin::Reply { issued_at: at1 },
    );
    w.enqueue(&[root, full], at1);
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    let first = *jobs.lock().unwrap();
    assert!(first >= 1);

    // An authoritative empty AccessibleId read (no ATTRS, so the class survives).
    let empty = row_snap(
        2,
        Some(1),
        "Ticket 2",
        None,
        None,
        PropMask::PRESENT | PropMask::ACCESSIBLE_ID,
    );
    let at2 = mirror.next_seq();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&empty)]),
        ApplyOrigin::Reply { issued_at: at2 },
    );
    w.enqueue(&[empty], at2);
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    let row = w.plugin_row_of(key(2)).expect("row");
    assert!(
        row.dom_id.is_none(),
        "authoritative empty id cleared dom_id"
    );
    assert_eq!(row.class.as_deref(), Some("row"), "class preserved");
    assert_eq!(*jobs.lock().unwrap(), first, "accessible-id watch detached");

    // A reply that did not read the property cannot bring the cleared id back from row_attrs.
    let absent = row_snap(2, Some(1), "Ticket 3", None, None, PropMask::PRESENT);
    let at3 = mirror.next_seq();
    mirror.apply(
        SnapshotBatch::new(vec![Arc::clone(&absent)]),
        ApplyOrigin::Reply { issued_at: at3 },
    );
    w.enqueue(&[absent], at3);
    while w.step(&mut mirror, Duration::from_millis(50)) {}
    let row = w.plugin_row_of(key(2)).expect("row");
    assert!(row.dom_id.is_none());
    assert_eq!(row.class.as_deref(), Some("row"));
}
