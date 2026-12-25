// SPDX-License-Identifier: GPL-3.0-or-later
//! Content-map surface (ADR-0039 §5.3): chooser cells, live labels, privacy, fallback and
//! explicit browse.map integration with the pure SOM snapshot.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::cast_possible_truncation,
    clippy::wildcard_enum_match_arm
)]

use std::sync::Arc;
use std::time::Instant;

use gorca_graph::{GraphKeys, TOOLKIT_GTK};
use gorca_map::{ArithmeticProfile, BuildOutcome, Vectors, build_default};
use gorca_mirror::ApplyOrigin;
use gorca_model::sem::{SemEntry, SemFlags, SemRole, Semantics};
use gorca_model::{ChildList, NodeSem, NodeSnapshot, PropMask, SnapshotBatch};

use super::chooser_prompt::type_text;
use super::*;
use crate::experience::ExperienceRuntime;
use crate::map::{MapRequest, MapRuntime};
use crate::mode::Mode;
use crate::reader::BackgroundMsg;
use crate::representation::{
    DEFAULT_CONTEXT, RepresentationRuntime, ScopeNodeRef, test_synthetic_content_index_with_targets,
};
use crate::review::cursor::ReviewNode;

const SECRET_CANARY: &str = "hunter2-map-canary";
const SENSITIVE_CANARY: &str = "sensitive-map-canary";

fn sem_snap(
    n: u64,
    role: SemRole,
    name: &str,
    parent: Option<u64>,
    kids: &[u64],
    secret: bool,
) -> Arc<NodeSnapshot> {
    let entry = Arc::new(SemEntry {
        sem: Semantics {
            role,
            flags: if secret {
                SemFlags::SECRET
            } else {
                SemFlags::empty()
            },
            ..Default::default()
        },
        name: (!name.is_empty()).then(|| Arc::from(name)),
        ..Default::default()
    });
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name((!name.is_empty()).then(|| Arc::from(name)))
            .with_parent(parent.map(key))
            .with_children(ChildList::Known(kids.iter().map(|k| key(*k)).collect()))
            .with_have(PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT)
            .with_sem(NodeSem {
                rec: None,
                entry: Some(entry),
            }),
    )
}

fn map_cfg() -> gorca_config::ExperimentalSettings {
    gorca_config::ExperimentalSettings {
        representation: true,
        related: true,
        semantic_graph: true,
        map_surface: true,
        experience: true,
        experience_map: true,
        ..gorca_config::ExperimentalSettings::default()
    }
}

struct MapFx {
    f: Fx,
    map: MapRuntime,
    experience: ExperienceRuntime,
    map_rx: Option<gorca_rt::mpsc::Receiver<MapRequest>>,
    repr_rx: Option<gorca_rt::mpsc::Receiver<crate::representation::ReprRequest>>,
}

/// Application root 1, window 2 with children 4..15. Nodes 7 (secret flag) and 8 (PasswordBox
/// role) are canaries that must never appear in labels or jumps.
fn map_setup() -> MapFx {
    let cfg = map_cfg();
    let (repr, repr_rx) = RepresentationRuntime::from_experimental(&cfg, GraphKeys::process_keys());
    let (experience, _) = ExperienceRuntime::from_experimental(&cfg, None);
    let (map, map_rx) = MapRuntime::from_experimental(&cfg, experience.clone());
    let mut f = fixture_with_representation(repr);
    f.reader.map = map.clone();
    f.reader.dir.set_root(app(), Some(key(1)));
    f.writer.set_graph_meta(gorca_graph::GraphMeta::new(
        gorca_graph::AppStableId::from_name("org.example.Map"),
        TOOLKIT_GTK,
        false,
    ));
    let children: Vec<u64> = (4..=15).collect();
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                sem_snap(1, SemRole::Application, "Map", None, &[2], false),
                sem_snap(2, SemRole::Window, "Map window", Some(1), &children, false),
                sem_snap(4, SemRole::StaticText, "Save document", Some(2), &[], false),
                sem_snap(5, SemRole::StaticText, "Save file", Some(2), &[], false),
                sem_snap(6, SemRole::StaticText, "Save page", Some(2), &[], false),
                sem_snap(7, SemRole::Paragraph, SECRET_CANARY, Some(2), &[], true),
                sem_snap(
                    8,
                    SemRole::PasswordBox,
                    SENSITIVE_CANARY,
                    Some(2),
                    &[],
                    false,
                ),
                sem_snap(9, SemRole::Button, "Open file", Some(2), &[], false),
                sem_snap(10, SemRole::Button, "Open folder", Some(2), &[], false),
                sem_snap(11, SemRole::Button, "Open tab", Some(2), &[], false),
                sem_snap(12, SemRole::Button, "Open window", Some(2), &[], false),
                sem_snap(13, SemRole::Checkbox, "Enable sync", Some(2), &[], false),
                sem_snap(
                    14,
                    SemRole::Checkbox,
                    "Enable notifications",
                    Some(2),
                    &[],
                    false,
                ),
                sem_snap(15, SemRole::Checkbox, "Enable updates", Some(2), &[], false),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(5) }),
        f.now,
    );
    drop(fx);
    MapFx {
        f,
        map,
        experience,
        map_rx,
        repr_rx,
    }
}

fn map_vectors() -> Vectors {
    let row = |x: f32, y: f32, z: f32, w: f32| vec![x, y, z, w];
    let rows = vec![
        row(2.0, 0.10, 0.0, 0.0),
        row(2.0, 0.20, 0.1, 0.0),
        row(2.0, 0.30, 0.0, 0.1),
        row(2.0, 0.40, 0.1, 0.0),
        row(0.10, 2.0, 0.0, 0.0),
        row(0.20, 2.0, 0.1, 0.0),
        row(0.30, 2.0, 0.0, 0.1),
        row(0.40, 2.0, 0.1, 0.0),
        row(0.0, 0.10, 2.0, 0.1),
        row(0.0, 0.20, 2.0, 0.2),
        row(0.1, 0.0, 2.0, 0.3),
        row(0.1, 0.0, 2.0, 0.4),
    ];
    Vectors::from_rows(4, &rows).expect("map vectors")
}

fn install_ready_map(
    mf: &mut MapFx,
) -> (
    crate::representation::RelatedKey,
    Arc<crate::map::MapSnapshot>,
) {
    let ctx =
        mf.f.reader
            .coverage_context()
            .expect("focus has a map scope");
    let map_key = mf.f.reader.representation.content_key(
        &ctx.source,
        mf.f.reader.representation.epoch(),
        mf.f.reader.representation_availability(),
        DEFAULT_CONTEXT,
    );
    let vectors = map_vectors();
    let BuildOutcome::Ready(map) =
        build_default(&vectors, ArithmeticProfile::Canonical, None).expect("map build")
    else {
        panic!("small fixture must build a ready map");
    };
    let targets: Vec<ScopeNodeRef> = (4..=15)
        .map(|n| ScopeNodeRef {
            scope: map_key.scope,
            node: ReviewNode::Node(key(n)),
        })
        .collect();
    let snapshot = crate::map::test_snapshot(map_key, 1, *map, targets);
    mf.map.test_install(Arc::clone(&snapshot));
    (map_key, snapshot)
}

fn expected_first_node(snapshot: &crate::map::MapSnapshot) -> u64 {
    let idx = snapshot
        .map()
        .non_empty_cells()
        .find_map(|cell| {
            snapshot
                .map()
                .cell_members(cell)
                .iter()
                .copied()
                .find(|&i| !(3..=4).contains(&i))
        })
        .expect("at least one non-secret cell");
    4 + u64::from(idx)
}

#[test]
fn ready_map_chooser_uses_live_labels_skips_secrets_filters_and_jumps() {
    let mut mf = map_setup();
    let (_map_key, snapshot) = install_ready_map(&mut mf);
    let expected = expected_first_node(&snapshot);
    let debug = format!("{snapshot:?}");
    assert!(!debug.contains(SECRET_CANARY));
    assert!(!debug.contains(SENSITIVE_CANARY));
    assert!(!debug.contains("Save document"));
    assert!(mf.experience.counters().map_bytes > 0);
    assert_eq!(mf.experience.layer_state_name("map.content"), "ready");

    let fx = mf.f.run(CoreCmd::BrowseMap, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Chooser { .. }));
    let said = spoken(&fx).join(" ");
    assert!(said.contains("content map"), "{said:?}");
    assert!(said.contains("item"), "{said:?}");
    assert!(
        said.contains("save") || said.contains("open") || said.contains("enable"),
        "first cell label must use live document/mirror text: {said:?}"
    );
    assert!(!said.contains(SECRET_CANARY), "{said:?}");
    assert!(!said.contains(SENSITIVE_CANARY), "{said:?}");
    assert!(!said.contains("password"), "{said:?}");
    assert!(!said.contains("confidence"), "{said:?}");
    assert!(!said.contains("quantization"), "{said:?}");

    let fxs = type_text(&mut mf.f, "save");
    let filtered = spoken(fxs.last().expect("last filter output")).join(" ");
    assert!(filtered.contains("save"), "{filtered:?}");
    assert!(!filtered.contains(SECRET_CANARY));
    assert!(!filtered.contains(SENSITIVE_CANARY));

    let _ = mf.f.run(CoreCmd::ChooserClearFilter, 1);
    let _ = mf.f.run(CoreCmd::ChooserFirst, 1);
    let fx = mf.f.run(CoreCmd::ChooserActivate, 1);
    assert!(
        mf.f.reader.chooser.is_none(),
        "chooser closes on activation"
    );
    assert!(matches!(mf.f.reader.mode(), Mode::Review { .. }));
    match mf.f.reader.mode() {
        Mode::Review { cursor, .. } => {
            assert_eq!(cursor.nav, ReviewNode::Node(key(expected)));
        }
        _ => panic!("review expected"),
    }
    let jumped = spoken(&fx).join(" ");
    assert!(!jumped.contains(SECRET_CANARY));
    assert!(!jumped.contains(SENSITIVE_CANARY));
    assert!(mf.map_rx.as_mut().is_some_and(|rx| rx.try_recv().is_err()));
}

#[test]
fn desktop_content_map_chooser_opens_with_live_cells() {
    let mut mf = map_setup();
    mf.f.reader.focus = crate::focus::FocusState::NoFocus;
    let ctx = mf.f.reader.coverage_context().expect("desktop scope");
    assert_eq!(ctx.source.scope(), gorca_graph::GraphScope::Desktop);
    let map_key = mf.f.reader.representation.content_key(
        &ctx.source,
        mf.f.reader.representation.epoch(),
        mf.f.reader.representation_availability(),
        DEFAULT_CONTEXT,
    );
    let vectors = map_vectors();
    let BuildOutcome::Ready(map) =
        build_default(&vectors, ArithmeticProfile::Canonical, None).expect("map build")
    else {
        panic!("small fixture must build a ready map");
    };
    let targets: Vec<ScopeNodeRef> = (4..=15)
        .map(|n| ScopeNodeRef {
            scope: gorca_graph::GraphScope::Surface(key(2)),
            node: ReviewNode::Node(key(n)),
        })
        .collect();
    let snapshot = crate::map::test_snapshot(map_key, 1, *map, targets);
    mf.map.test_install(Arc::clone(&snapshot));
    mf.f.reader.experience = mf.experience.clone();
    let fx = mf.f.run(CoreCmd::BrowseMap, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Chooser { .. }));
    let said = spoken(&fx).join(" ");
    assert!(said.contains("content map"), "{said:?}");
    assert!(said.contains("item"), "{said:?}");
    assert!(
        said.contains("save") || said.contains("open") || said.contains("enable"),
        "desktop cell label must use a live mirror label: {said:?}"
    );
    assert!(!said.contains(SECRET_CANARY));
    assert!(!said.contains(SENSITIVE_CANARY));
}

#[test]
fn map_chooser_closes_and_cache_clears_on_privacy_revocation() {
    let mut mf = map_setup();
    let (map_key, _snapshot) = install_ready_map(&mut mf);
    assert!(mf.map.cached_bytes() > 0);
    let _ = mf.f.run(CoreCmd::BrowseMap, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Chooser { .. }));
    let fx = mf.f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::PrivacyRevoked),
        mf.f.now,
    );
    assert!(spoken(&fx).is_empty(), "revocation is silent");
    assert!(mf.f.reader.chooser.is_none());
    assert_eq!(
        mf.map.cached_bytes(),
        0,
        "privacy revocation clears map RAM"
    );
    assert!(matches!(
        mf.map.lookup(&map_key),
        crate::map::MapLookup::Missing
    ));
    assert_eq!(mf.experience.layer_state_name("map.content"), "degraded");
}

#[test]
fn disabled_map_is_stable_and_missing_map_falls_back_explicitly() {
    let mut off = fixture();
    let first = spoken(&off.run(CoreCmd::BrowseMap, 1)).join(" ");
    let second = spoken(&off.run(CoreCmd::BrowseMap, 1)).join(" ");
    assert_eq!(first, second, "off path is deterministic");
    assert!(first.contains("not enabled"), "{first:?}");
    assert!(off.reader.chooser.is_none());

    // Enabled runtime with no snapshot: explicit fallback, a queued related build, no auto map.
    let mut mf = map_setup();
    let ctx = mf.f.reader.coverage_context().expect("focus scope");
    let map_key = mf.f.reader.representation.content_key(
        &ctx.source,
        mf.f.reader.representation.epoch(),
        mf.f.reader.representation_availability(),
        DEFAULT_CONTEXT,
    );
    let fx = mf.f.run(CoreCmd::BrowseMap, 1);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("map"), "{said:?}");
    assert!(!said.contains(SECRET_CANARY));
    assert!(mf.f.reader.chooser.is_none());
    assert!(matches!(mf.f.reader.mode(), Mode::Focus));
    assert_eq!(mf.map.cached_bytes(), 0);
    assert_eq!(mf.experience.layer_state_name("map.content"), "starting");
    assert!(mf.map_rx.as_mut().is_some_and(|rx| rx.try_recv().is_err()));
    let req = mf
        .repr_rx
        .as_mut()
        .and_then(|rx| rx.try_recv().ok())
        .expect("missing map queues the content index build");
    assert!(matches!(
        req.kind,
        crate::representation::ReprRequestKind::RelatedBuild { .. }
    ));

    // A ready content index with no map queues the map worker job instead of rebuilding content.
    let mut views = Vec::new();
    let mut targets = Vec::new();
    for i in 0..12u64 {
        let mut text = vec![0.0f32; 256];
        text[0] = if i % 2 == 0 { 0.8 } else { -0.8 };
        text[1] = if i % 4 < 2 { 0.3 } else { -0.3 };
        let mut vectors: [Option<Arc<[f32]>>; 5] = Default::default();
        vectors[0] = Some(Arc::from(text));
        views.push(Some(
            gorca_content::ViewSet::new(gorca_content::View::Text.bit(), vectors)
                .expect("view set"),
        ));
        targets.push(ScopeNodeRef {
            scope: map_key.scope,
            node: ReviewNode::Node(key(4 + i)),
        });
    }
    let index = Arc::new(test_synthetic_content_index_with_targets(
        views, targets, map_key,
    ));
    mf.f.reader.representation.test_install_related(
        &ctx.source,
        mf.f.reader.representation.epoch(),
        &mf.f.reader.representation_availability(),
        &DEFAULT_CONTEXT,
        Arc::clone(&index),
    );
    let fx = mf.f.run(CoreCmd::BrowseMap, 1);
    let said = spoken(&fx).join(" ");
    assert!(said.contains("map"), "{said:?}");
    assert!(mf.f.reader.chooser.is_none());
    let req = mf
        .map_rx
        .as_mut()
        .and_then(|rx| rx.try_recv().ok())
        .expect("warm content index queues the map build");
    assert_eq!(req.key, map_key);
}

// ---- 0.9b: full Mode::Map over content and experience maps --------------------------------

fn experience_state() -> gorca_exp::ExperienceMapState {
    let cmd_a = CoreCmd::InfoWhereAmI as u16;
    let cmd_b = CoreCmd::InfoWindowTitle as u16;
    let mut samples = Vec::new();
    for i in 0..64usize {
        let feats = [
            u8::try_from(i % 3).unwrap_or(0),
            u8::try_from(28 + (i % 4) * 4).unwrap_or(0),
            u8::try_from(i % 4).unwrap_or(0),
            u8::try_from(i % 8).unwrap_or(0),
            u8::try_from(i % 3).unwrap_or(0),
            0,
            0,
            0,
            0,
            0,
        ];
        let command = if i % 3 == 0 { cmd_b } else { cmd_a };
        samples.push(gorca_exp::ExperienceMapSample { feats, command });
    }
    match gorca_exp::build_experience_map(&samples, gorca_map::ArithmeticProfile::Canonical, None)
        .expect("experience map build")
    {
        gorca_exp::ExperienceMapBuild::Ready(state) => *state,
        gorca_exp::ExperienceMapBuild::Fallback(reason) => {
            panic!("experience fixture fell back: {reason:?}")
        }
    }
}

fn experience_map_setup() -> (Fx, ExperienceRuntime, Arc<gorca_exp::ExperienceMapState>) {
    let cfg = gorca_config::ExperimentalSettings {
        experience: true,
        experience_map: true,
        ..gorca_config::ExperimentalSettings::default()
    };
    let (experience, _rx) = ExperienceRuntime::from_experimental(&cfg, None);
    let state = Arc::new(experience_state());
    experience.publish_map_snapshot(Arc::clone(&state), 1);
    let mut f = fixture();
    f.reader.experience = experience.clone();
    (f, experience, state)
}

#[test]
fn content_map_mode_navigates_members_lens_where_focus_and_activate() {
    let mut mf = map_setup();
    let (_map_key, _snapshot) = install_ready_map(&mut mf);
    let fx = mf.f.run(CoreCmd::MapOpen, 1);
    let said = spoken(&fx).join(" ");
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(said.contains("item"), "{said:?}");
    assert!(!said.contains(SECRET_CANARY));
    assert!(!said.contains(SENSITIVE_CANARY));
    let session = mf.f.reader.map_mode.as_ref().expect("map session");
    let start = session.current_cell();
    let level = session.level().expect("level");
    // Step in a direction with a non-empty neighbour and verify the O(1) table result.
    let mut moved = None;
    for dir in [
        gorca_map::MapDir::Right,
        gorca_map::MapDir::Left,
        gorca_map::MapDir::Down,
        gorca_map::MapDir::Up,
    ] {
        if let Some(next) = level.step(start, dir) {
            moved = Some((dir, next));
            break;
        }
    }
    if let Some((dir, expected)) = moved {
        let cmd = match dir {
            gorca_map::MapDir::Right => CoreCmd::MapMoveRight,
            gorca_map::MapDir::Left => CoreCmd::MapMoveLeft,
            gorca_map::MapDir::Down => CoreCmd::MapMoveDown,
            gorca_map::MapDir::Up => CoreCmd::MapMoveUp,
        };
        let fx = mf.f.run(cmd, 1);
        let session = mf.f.reader.map_mode.as_ref().expect("session");
        assert_eq!(session.current_cell(), expected);
        assert!(!spoken(&fx).join(" ").contains(SECRET_CANARY));
        // Focus goes back to the cell of the anchor item.
        let fx = mf.f.run(CoreCmd::MapFocus, 1);
        assert_eq!(
            mf.f.reader
                .map_mode
                .as_ref()
                .expect("session")
                .current_cell(),
            start
        );
        assert!(!spoken(&fx).is_empty());
    }
    // Lens cycles Topic -> Kind -> Mixed with a fresh cell label.
    let before = mf.f.reader.map_mode.as_ref().expect("session").lens;
    let _ = mf.f.run(CoreCmd::MapLens, 1);
    let after = mf.f.reader.map_mode.as_ref().expect("session").lens;
    assert_eq!(after, before.next());
    // Where am I reports row/column and the label.
    let fx = mf.f.run(CoreCmd::MapWhere, 1);
    let where_said = spoken(&fx).join(" ");
    assert!(
        where_said.contains("row") && where_said.contains("column"),
        "{where_said:?}"
    );
    assert!(where_said.contains("item"), "{where_said:?}");
    // Zoom in opens Members for a small cell; members next wraps; zoom out returns.
    let fx = mf.f.run(CoreCmd::MapZoomIn, 1);
    assert!(
        matches!(
            mf.f.reader.map_mode.as_ref().expect("session").nav,
            crate::map::MapNav::Members { .. }
        ),
        "small content cell opens members: {:?}",
        spoken(&fx)
    );
    let members = {
        let session = mf.f.reader.map_mode.as_ref().expect("session");
        crate::map::map_cell_member_list(session, &mf.f.reader.dir)
    };
    let first_label = members[0].label().to_owned();
    let fx = mf.f.run(CoreCmd::MapMembersNext, 1);
    let next_label = spoken(&fx).join(" ");
    assert!(!next_label.is_empty());
    if members.len() > 1 {
        assert_eq!(next_label, members[1].label());
    } else {
        assert_eq!(next_label, first_label);
    }
    let fx = mf.f.run(CoreCmd::MapZoomOut, 1);
    assert!(matches!(
        mf.f.reader.map_mode.as_ref().expect("session").nav,
        crate::map::MapNav::Overview { .. }
    ));
    assert!(!spoken(&fx).is_empty());
    // Activate the first member: exits the map and jumps to that live target (never a secret).
    let target = members
        .iter()
        .find_map(|m| match m {
            crate::map::MapMember::Content { target, .. } => Some(*target),
            crate::map::MapMember::Experience { .. } => None,
        })
        .expect("content member");
    let _ = mf.f.run(CoreCmd::MapActivate, 1);
    assert!(!matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(matches!(mf.f.reader.mode(), Mode::Review { .. }));
    match mf.f.reader.mode() {
        Mode::Review { cursor, .. } => assert_eq!(cursor.nav, target.node),
        _ => panic!("review expected"),
    }
}

#[test]
fn map_state_machine_matches_adr_0002_for_arrows_enter_escape_members_lens_where_focus() {
    let mut mf = map_setup();
    let (_map_key, _snapshot) = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    let start_cell =
        mf.f.reader
            .map_mode
            .as_ref()
            .expect("session")
            .current_cell();
    let nav =
        |reader: &crate::reader::Reader| reader.map_mode.as_ref().expect("session").nav.clone();
    assert!(matches!(
        nav(&mf.f.reader),
        crate::map::MapNav::Overview { .. }
    ));

    // Overview -> Members on Enter (small cell), at member 0 of the same cell.
    let fx = mf.f.run(CoreCmd::MapZoomIn, 1);
    let members = {
        let session = mf.f.reader.map_mode.as_ref().expect("session");
        crate::map::map_cell_member_list(session, &mf.f.reader.dir)
    };
    assert!(!members.is_empty());
    assert!(
        matches!(
            nav(&mf.f.reader),
            crate::map::MapNav::Members { cell, idx: 0 } if cell == start_cell
        ),
        "Enter in Overview opens Members: {:?}",
        spoken(&fx)
    );
    let len = members.len();
    // Down/Up and Tab/Shift+Tab walk members in document order; Left/Right stay put.
    if len > 1 {
        let _ = mf.f.run(CoreCmd::MapMoveDown, 1);
        assert!(matches!(
            nav(&mf.f.reader),
            crate::map::MapNav::Members { idx: 1, .. }
        ));
        let _ = mf.f.run(CoreCmd::MapMoveUp, 1);
        assert!(matches!(
            nav(&mf.f.reader),
            crate::map::MapNav::Members { idx: 0, .. }
        ));
        let _ = mf.f.run(CoreCmd::MapMembersNext, 1);
        assert!(matches!(
            nav(&mf.f.reader),
            crate::map::MapNav::Members { idx: 1, .. }
        ));
        let _ = mf.f.run(CoreCmd::MapMoveDown, 1);
        let expected = if len > 2 { 2 } else { 0 };
        assert!(matches!(
            nav(&mf.f.reader),
            crate::map::MapNav::Members { idx, .. } if idx == expected
        ));
        let _ = mf.f.run(CoreCmd::MapMoveUp, 1);
        assert!(matches!(
            nav(&mf.f.reader),
            crate::map::MapNav::Members { idx: 1, .. }
        ));
    }
    let before = nav(&mf.f.reader);
    let _ = mf.f.run(CoreCmd::MapMoveLeft, 1);
    let _ = mf.f.run(CoreCmd::MapMoveRight, 1);
    assert_eq!(nav(&mf.f.reader), before, "Left/Right do not move members");

    // Escape / zoom out pops Members -> Overview, keeping the cell.
    let _ = mf.f.run(CoreCmd::MapZoomOut, 1);
    assert!(matches!(
        nav(&mf.f.reader),
        crate::map::MapNav::Overview { .. }
    ));
    let _ = mf.f.run(CoreCmd::MapZoomOut, 1);
    assert!(
        !matches!(mf.f.reader.mode(), Mode::Map { .. }),
        "zoom out at the top level exits the map"
    );

    // Enter in Members is the primary action: it activates the current member and exits.
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    let _ = mf.f.run(CoreCmd::MapZoomIn, 1);
    if len > 1 {
        let _ = mf.f.run(CoreCmd::MapMoveDown, 1);
    }
    let fx = mf.f.run(CoreCmd::MapZoomIn, 1);
    assert!(
        !matches!(mf.f.reader.mode(), Mode::Map { .. }),
        "Enter in Members activates and exits: {:?}",
        spoken(&fx)
    );
    let activation = spoken(&fx).join(" ");
    assert!(
        !activation.contains("not available"),
        "current member must be available: {activation:?}"
    );

    // Tab in Overview is a no-op; lens cycles Topic -> Kind -> Mixed -> Topic; where reports
    // coordinates; focus returns to the anchor cell.
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    let start_nav = nav(&mf.f.reader);
    let _ = mf.f.run(CoreCmd::MapMembersNext, 1);
    let _ = mf.f.run(CoreCmd::MapMembersPrev, 1);
    assert_eq!(nav(&mf.f.reader), start_nav);
    let lens0 = mf.f.reader.map_mode.as_ref().expect("session").lens;
    for _ in 0..3 {
        let _ = mf.f.run(CoreCmd::MapLens, 1);
    }
    assert_eq!(mf.f.reader.map_mode.as_ref().expect("session").lens, lens0);
    let where_said = spoken(&mf.f.run(CoreCmd::MapWhere, 1)).join(" ");
    assert!(
        where_said.contains("row") && where_said.contains("column"),
        "{where_said:?}"
    );
    let _ = mf.f.run(CoreCmd::MapFocus, 1);
    assert!(matches!(
        nav(&mf.f.reader),
        crate::map::MapNav::Overview { cell, .. } if cell == start_cell
    ));
}

#[test]
fn content_map_refresh_with_no_visible_cell_exits_with_unavailable() {
    let mut mf = map_setup();
    let (map_key, snapshot) = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    // A newer ready generation whose targets are all gone or secret has no live visible cell.
    let empty = crate::map::test_snapshot(
        map_key,
        snapshot.generation() + 1,
        snapshot.map().clone(),
        Vec::new(),
    );
    mf.map.test_install(empty);
    let fx = mf.f.run(CoreCmd::MapMoveUp, 1);
    let said = spoken(&fx).join(" ");
    assert!(
        !matches!(mf.f.reader.mode(), Mode::Map { .. }),
        "empty refreshed map must exit: {said:?}"
    );
    assert!(mf.f.reader.map_mode.is_none());
    assert!(said.contains("not available"), "{said:?}");
}

#[test]
fn content_map_mode_refreshes_last_ready_generation_and_exits_on_revocation() {
    let mut mf = map_setup();
    let (map_key, snapshot) = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    let start =
        mf.f.reader
            .map_mode
            .as_ref()
            .expect("session")
            .current_cell();
    // Publish a newer ready generation with the same map and targets.
    let next = crate::map::test_snapshot(
        map_key,
        snapshot.generation() + 1,
        snapshot.map().clone(),
        snapshot.targets().to_vec(),
    );
    mf.map.test_install(Arc::clone(&next));
    let fx = mf.f.reader.handle(ReaderMsg::Timer, mf.f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(
        mf.f.reader
            .map_mode
            .as_ref()
            .expect("session")
            .current_cell(),
        start
    );
    let fx = mf.f.run(CoreCmd::MapWhere, 1);
    assert!(!spoken(&fx).join(" ").is_empty());
    // Privacy revocation never keeps a map open and leaks no canary.
    let fx = mf.f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::PrivacyRevoked),
        mf.f.now,
    );
    let said = spoken(&fx).join(" ");
    assert!(!matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(mf.f.reader.map_mode.is_none());
    assert!(!said.contains(SECRET_CANARY));
    assert!(!said.contains(SENSITIVE_CANARY));
    assert_eq!(mf.map.cached_bytes(), 0);
}

#[test]
fn experience_map_mode_labels_members_where_and_activate() {
    let (mut f, _experience, state) = experience_map_setup();
    let fx = f.run(CoreCmd::MapOpen, 1);
    let said = spoken(&fx).join(" ");
    assert!(matches!(f.reader.mode(), Mode::Map { .. }), "{said:?}");
    assert!(said.contains("situation"), "localized cell label: {said:?}");
    assert!(!said.contains("unknown"), "{said:?}");
    // Where am I includes coordinates and the localized label.
    let fx = f.run(CoreCmd::MapWhere, 1);
    let where_said = spoken(&fx).join(" ");
    assert!(
        where_said.contains("row 1") || where_said.contains("row 2"),
        "{where_said:?}"
    );
    assert!(where_said.contains("situation"), "{where_said:?}");
    // Lens cycle changes the localized label.
    let fx = f.run(CoreCmd::MapLens, 1);
    assert!(!spoken(&fx).is_empty());
    // Zoom enters the command habit members and activation runs the top command.
    let fx = f.run(CoreCmd::MapZoomIn, 1);
    assert!(
        matches!(
            f.reader.map_mode.as_ref().expect("session").nav,
            crate::map::MapNav::Members { .. }
        ),
        "{:?}",
        spoken(&fx)
    );
    let fx = f.run(CoreCmd::MapActivate, 1);
    assert!(!matches!(f.reader.mode(), Mode::Map { .. }));
    let activation = spoken(&fx).join(" ");
    assert!(
        !activation.contains("not available"),
        "top command should run in the resume context: {activation:?}"
    );
    assert!(state.total_items() > 0);
    // No user text or scores leak into the labels.
    let debug = format!("{state:?}");
    for needle in ["canary", "confidence", "quantization", "https://"] {
        assert!(!debug.contains(needle), "debug leaked {needle}");
    }
}

#[test]
fn experience_map_refreshes_and_exits_when_the_snapshot_is_cleared() {
    let (mut f, experience, state) = experience_map_setup();
    let _ = f.run(CoreCmd::MapOpen, 1);
    let start = f.reader.map_mode.as_ref().expect("session").current_cell();
    experience.publish_map_snapshot(Arc::clone(&state), 2);
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(
        f.reader.map_mode.as_ref().expect("session").current_cell(),
        start
    );
    // Reset clears the published snapshot; timer leaves the map with an announcement.
    let _ = experience.request_reset(false);
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert!(!matches!(f.reader.mode(), Mode::Map { .. }));
    assert!(f.reader.map_mode.is_none());
    assert!(!spoken(&fx).is_empty());
}

#[test]
fn browse_experience_map_chooser_lists_labels_and_runs_top_command() {
    let (mut f, _experience, _state) = experience_map_setup();
    // Focus the fixture first so the chooser has a resume base.
    let fx = f.run(CoreCmd::BrowseExperienceMap, 1);
    let said = spoken(&fx).join(" ");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }), "{said:?}");
    assert!(said.contains("experience map"), "{said:?}");
    assert!(said.contains("situation"), "{said:?}");
    let fx = f.run(CoreCmd::ChooserActivate, 1);
    assert!(!matches!(f.reader.mode(), Mode::Chooser { .. }));
    let activation = spoken(&fx).join(" ");
    assert!(!activation.contains("not available"), "{activation:?}");
}

#[test]
fn map_source_selects_both_ready_sources_while_map_open_stays_content_first() {
    let mut mf = map_setup();
    let _ = install_ready_map(&mut mf);
    let state = Arc::new(experience_state());
    mf.experience.publish_map_snapshot(Arc::clone(&state), 1);
    mf.f.reader.experience = mf.experience.clone();
    assert!(mf.experience.map_snapshot().is_some());

    // `map.open` keeps its content-first default even with both maps ready.
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(matches!(
        mf.f.reader.map_mode.as_ref().expect("session").source,
        crate::map::MapSource::Content { .. }
    ));
    let _ = mf.f.run(CoreCmd::MapExit, 1);

    // `map.source` opens the explicit source chooser; first item is the content source.
    let fx = mf.f.run(CoreCmd::MapSource, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Chooser { .. }));
    let said = spoken(&fx).join(" ");
    assert!(said.contains("map source"), "{said:?}");
    assert!(said.contains("content map"), "{said:?}");
    assert!(said.contains("1 of 2"), "{said:?}");
    let _ = mf.f.run(CoreCmd::ChooserActivate, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(matches!(
        mf.f.reader.map_mode.as_ref().expect("session").source,
        crate::map::MapSource::Content { .. }
    ));
    let _ = mf.f.run(CoreCmd::MapExit, 1);

    // The second item opens the experience source.
    let _ = mf.f.run(CoreCmd::MapSource, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Chooser { .. }));
    let _ = mf.f.run(CoreCmd::ChooserNext, 1);
    let _ = mf.f.run(CoreCmd::ChooserActivate, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(matches!(
        mf.f.reader.map_mode.as_ref().expect("session").source,
        crate::map::MapSource::Experience { .. }
    ));
}

#[test]
fn map_source_opens_a_single_ready_source_and_falls_back_when_unavailable() {
    // Content only: opens directly without a chooser.
    let mut mf = map_setup();
    let _ = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapSource, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(matches!(
        mf.f.reader.map_mode.as_ref().expect("session").source,
        crate::map::MapSource::Content { .. }
    ));

    // Experience only: opens directly without a chooser.
    let (mut f, _experience, _state) = experience_map_setup();
    let _ = f.run(CoreCmd::MapSource, 1);
    assert!(matches!(f.reader.mode(), Mode::Map { .. }));
    assert!(matches!(
        f.reader.map_mode.as_ref().expect("session").source,
        crate::map::MapSource::Experience { .. }
    ));

    // Neither ready: `map.source` delegates to `map.open`'s explicit off fallback.
    let mut off = fixture();
    let fx = off.run(CoreCmd::MapSource, 1);
    assert_eq!(spoken(&fx), ["content map is not enabled"]);
    assert!(matches!(off.reader.mode(), Mode::Focus));

    // Both ready, then both maps disappear before activation: explicit fallback, no map opens.
    let mut both = map_setup();
    let _ = install_ready_map(&mut both);
    both.experience
        .publish_map_snapshot(Arc::new(experience_state()), 1);
    both.f.reader.experience = both.experience.clone();
    let _ = both.f.run(CoreCmd::MapSource, 1);
    assert!(matches!(both.f.reader.mode(), Mode::Chooser { .. }));
    both.map.clear();
    both.experience.clear_map_snapshot();
    let fx = both.f.run(CoreCmd::ChooserActivate, 1);
    assert!(!matches!(both.f.reader.mode(), Mode::Map { .. }));
    let said = spoken(&fx).join(" ");
    assert!(said.contains("not available"), "{said:?}");
}

#[test]
fn map_commands_outside_map_mode_are_unavailable_and_flag_off_is_unchanged() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::MapMoveUp, 1);
    assert!(!spoken(&fx).is_empty());
    assert!(matches!(f.reader.mode(), Mode::Focus));
    // Experience map flag off: browse.experience_map and map.open fall back exactly.
    let off_said = spoken(&f.run(CoreCmd::BrowseExperienceMap, 1)).join(" ");
    assert!(off_said.contains("not available"), "{off_said:?}");
    let off_said2 = spoken(&f.run(CoreCmd::BrowseExperienceMap, 1)).join(" ");
    assert_eq!(off_said, off_said2);
    let _ = f.run(CoreCmd::MapOpen, 1);
    assert!(matches!(f.reader.mode(), Mode::Focus));
    assert!(f.reader.map_mode.is_none());
}

#[test]
fn content_map_mode_exits_when_its_scope_is_dropped() {
    let mut mf = map_setup();
    let (map_key, _snapshot) = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    assert!(matches!(mf.f.reader.mode(), Mode::Map { .. }));
    let fx = match map_key.scope {
        gorca_graph::GraphScope::Surface(surface) => mf.f.reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::NodeRemoved(surface)),
            mf.f.now,
        ),
        gorca_graph::GraphScope::Document(doc) => {
            mf.f.reader
                .handle(ReaderMsg::Doc(crate::DocNotice::Gone { doc }), mf.f.now)
        }
        gorca_graph::GraphScope::Desktop => {
            panic!("surface focus map must not be a desktop scope")
        }
    };
    assert!(!matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(mf.f.reader.map_mode.is_none());
    assert!(!spoken(&fx).is_empty(), "scope-gone exit is announced");
}

#[test]
fn map_mode_labels_follow_the_ui_language_in_russian() {
    let _ru = gorca_i18n::scoped(gorca_i18n::Lang::Ru);
    let (mut f, _experience, _state) = experience_map_setup();
    let said = spoken(&f.run(CoreCmd::MapOpen, 1)).join(" ");
    assert!(
        said.contains("фокус") || said.contains("случа") || said.contains("в основном"),
        "russian experience label: {said:?}"
    );
    let mut mf = map_setup();
    let _ = install_ready_map(&mut mf);
    let said = spoken(&mf.f.run(CoreCmd::MapOpen, 1)).join(" ");
    assert!(
        said.contains("элемент") || said.contains("в основном"),
        "russian content label: {said:?}"
    );
}

#[test]
fn map_move_at_the_edge_cues_or_speaks_the_fallback() {
    use gorca_output_api::{CueCaps, CueError, CueId, CueSink};

    struct MapAudible;
    impl CueSink for MapAudible {
        fn caps(&self) -> CueCaps {
            CueCaps {
                overlaps_speech: false,
                audible: true,
            }
        }
        fn play(&self, _cue: CueId) -> Result<(), CueError> {
            Ok(())
        }
    }

    // No audible sink: the edge uses the words fallback.
    let mut mf = map_setup();
    let _ = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    let mut reached = false;
    for _ in 0..80 {
        let before =
            mf.f.reader
                .map_mode
                .as_ref()
                .expect("session")
                .current_cell();
        let fx = mf.f.run(CoreCmd::MapMoveUp, 1);
        let after =
            mf.f.reader
                .map_mode
                .as_ref()
                .expect("session")
                .current_cell();
        if after == before {
            assert!(!spoken(&fx).is_empty(), "edge speech fallback without cues");
            reached = true;
            break;
        }
    }
    assert!(reached, "up repeatedly must reach the map edge");

    // Audible cue sink: the edge is a cue and says nothing.
    let mut mf = map_setup();
    let _ = install_ready_map(&mut mf);
    let _ = mf.f.run(CoreCmd::MapOpen, 1);
    mf.f.reader.cues = crate::feedback::CueSlot(Some(Arc::new(MapAudible)));
    for _ in 0..80 {
        let before =
            mf.f.reader
                .map_mode
                .as_ref()
                .expect("session")
                .current_cell();
        let fx = mf.f.run(CoreCmd::MapMoveUp, 1);
        let after =
            mf.f.reader
                .map_mode
                .as_ref()
                .expect("session")
                .current_cell();
        if after == before {
            assert!(spoken(&fx).is_empty(), "edge cue suppresses words");
            assert!(
                fx.iter()
                    .any(|e| matches!(e, ReaderEffect::Cue(CueId::Boundary))),
                "edge cue reached the sink"
            );
            break;
        }
    }
}

#[test]
fn content_map_with_only_secret_members_falls_back_to_elements() {
    let mut mf = map_setup();
    let ctx = mf.f.reader.coverage_context().expect("focus scope");
    let map_key = mf.f.reader.representation.content_key(
        &ctx.source,
        mf.f.reader.representation.epoch(),
        mf.f.reader.representation_availability(),
        DEFAULT_CONTEXT,
    );
    let vectors = map_vectors();
    let gorca_map::BuildOutcome::Ready(map) =
        gorca_map::build_default(&vectors, ArithmeticProfile::Canonical, None).expect("map")
    else {
        panic!("fixture map");
    };
    // Every map target is a secret/password canary: no cell has a visible member.
    let targets: Vec<ScopeNodeRef> = (0..12)
        .map(|i| ScopeNodeRef {
            scope: map_key.scope,
            node: ReviewNode::Node(key(if i % 2 == 0 { 7 } else { 8 })),
        })
        .collect();
    let snapshot = crate::map::test_snapshot(map_key, 1, *map, targets);
    mf.map.test_install(Arc::clone(&snapshot));
    let fx = mf.f.run(CoreCmd::MapOpen, 1);
    let said = spoken(&fx).join(" ");
    assert!(!matches!(mf.f.reader.mode(), Mode::Map { .. }));
    assert!(mf.f.reader.map_mode.is_none());
    assert!(!said.contains(SECRET_CANARY), "{said:?}");
    assert!(!said.contains(SENSITIVE_CANARY), "{said:?}");
    assert!(
        said.contains("map") || said.contains("elements"),
        "explicit fallback: {said:?}"
    );
}
