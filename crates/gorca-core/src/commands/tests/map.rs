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
