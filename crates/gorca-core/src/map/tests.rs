// SPDX-License-Identifier: GPL-3.0-or-later
//! Content map runtime/worker: build, bounds, fallbacks, deadline, fault isolation and privacy.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cast_sign_loss
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_config::ExperimentalSettings;
use gorca_content::{View, ViewSet};
use gorca_graph::GraphScope;
use gorca_model::{AppId, ConnectorId, Epoch, LocalId, NodeKey};
use gorca_rt::CancellationToken;

use super::run_worker_supervised;
use super::runtime::{MAP_MAX_BYTES, MapLookup, MapRuntime, MapSnapshot};
use crate::experience::ExperienceRuntime;
use crate::representation::{
    CONTENT_INDEX_VERSION, RelatedIndex, RelatedKey, ScopeNodeRef,
    test_synthetic_content_index_with_targets,
};
use crate::review::cursor::ReviewNode;

const LAYER: &str = "map.content";

fn node_key(n: u64) -> NodeKey {
    NodeKey {
        app: AppId {
            connector: ConnectorId(1),
            serial: 1,
        },
        local: LocalId(n),
    }
}

fn cfg() -> ExperimentalSettings {
    ExperimentalSettings {
        representation: true,
        semantic_graph: true,
        map_surface: true,
        // Map-only state: the experience layer stays off even though it is on by default.
        experience: false,
        ..ExperimentalSettings::default()
    }
}

fn key_at(revision: u64) -> RelatedKey {
    RelatedKey {
        scope: GraphScope::Surface(node_key(1)),
        revision,
        epoch: Epoch(1),
        avail_mask: 1,
        availability: [1000, 0, 0],
        context: [1000, 1000, 1000],
        params_version: CONTENT_INDEX_VERSION,
    }
}

fn view(x: f32, y: f32) -> ViewSet {
    let mut text = vec![0.0f32; 256];
    text[0] = x;
    text[1] = y;
    text[2] = 0.1f32;
    let mut vectors: [Option<Arc<[f32]>>; 5] = Default::default();
    vectors[0] = Some(Arc::from(text));
    ViewSet::new(View::Text.bit(), vectors).unwrap()
}

fn index_for(key: RelatedKey, items: usize) -> Arc<RelatedIndex> {
    let mut views = Vec::with_capacity(items);
    let mut targets = Vec::with_capacity(items);
    for i in 0..items {
        let x = if i % 2 == 0 { 0.8f32 } else { -0.8 };
        let y = if i % 4 < 2 { 0.3f32 } else { -0.3 };
        views.push(Some(view(x, y)));
        targets.push(ScopeNodeRef {
            scope: key.scope,
            node: ReviewNode::Node(node_key(10 + i as u64)),
        });
    }
    Arc::new(test_synthetic_content_index_with_targets(
        views, targets, key,
    ))
}

fn index_entries(key: RelatedKey, entries: &[(u64, f32, f32)]) -> Arc<RelatedIndex> {
    let mut views = Vec::with_capacity(entries.len());
    let mut targets = Vec::with_capacity(entries.len());
    for &(id, x, y) in entries {
        views.push(Some(view(x, y)));
        targets.push(ScopeNodeRef {
            scope: key.scope,
            node: ReviewNode::Node(node_key(10 + id)),
        });
    }
    Arc::new(test_synthetic_content_index_with_targets(
        views, targets, key,
    ))
}

fn base_entries() -> Vec<(u64, f32, f32)> {
    (0..24)
        .map(|i| {
            let x = if i % 2 == 0 { 0.8f32 } else { -0.8 };
            let y = if i % 4 < 2 { 0.3f32 } else { -0.3 };
            (i as u64, x, y)
        })
        .collect()
}

async fn wait_lookup<F>(runtime: &MapRuntime, key: &RelatedKey, mut predicate: F) -> MapLookup
where
    F: FnMut(&MapLookup) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let lookup = runtime.lookup(key);
        if predicate(&lookup) {
            return lookup;
        }
        assert!(
            Instant::now() < deadline,
            "map lookup did not converge: {lookup:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_ready(runtime: &MapRuntime, key: &RelatedKey) -> Arc<MapSnapshot> {
    match wait_lookup(
        runtime,
        key,
        |l| matches!(l, MapLookup::Ready(snapshot) if snapshot.key == *key),
    )
    .await
    {
        MapLookup::Ready(snapshot) => snapshot,
        other @ (MapLookup::Pending
        | MapLookup::Fallback(_)
        | MapLookup::Failed
        | MapLookup::Missing
        | MapLookup::Disabled) => panic!("expected ready, got {other:?}"),
    }
}

#[tokio::test]
async fn worker_builds_within_budget_tracks_layer_drops_and_recovers_from_panic_and_timeout() {
    let settings = cfg();
    let (experience, exp_rx) = ExperienceRuntime::from_experimental(&settings, None);
    assert!(
        exp_rx.is_none(),
        "map-only state spawns no experience worker"
    );
    assert!(!experience.is_enabled());
    assert!(experience.map_surface_enabled());
    assert_eq!(experience.layer_state_name(LAYER), "starting");
    let (runtime, rx) = MapRuntime::from_experimental(&settings, experience.clone());
    let rx = rx.expect("map worker queue");
    let token = CancellationToken::new();
    let handle = tokio::spawn(run_worker_supervised(runtime.clone(), rx, token.clone()));

    let key = key_at(1);
    let index = index_for(key, 24);
    assert!(runtime.request(key, Arc::clone(&index)));
    let snapshot = wait_ready(&runtime, &key).await;
    assert_eq!(snapshot.map().item_count(), 24);
    assert!(snapshot.map().cell_count() >= 16);
    assert!(snapshot.map().metrics().filled_cells >= 2);
    assert!(snapshot.bytes() <= MAP_MAX_BYTES);
    assert_eq!(runtime.cached_bytes(), snapshot.bytes());
    assert_eq!(experience.counters().map_builds, 1);
    assert_eq!(experience.counters().map_bytes, snapshot.bytes() as u64);
    assert_eq!(experience.layer_state_name(LAYER), "ready");
    // No text or labels are stored in the runtime snapshot.
    let debug = format!("{snapshot:?}");
    assert!(!debug.contains("Button"));
    assert!(snapshot.map().explain_cell(gorca_map::CellId(0)).is_some());

    // A duplicate request while ready is a no-op; a new revision updates while serving old.
    assert!(!runtime.request(key, Arc::clone(&index)));
    let key2 = key_at(2);
    let index2 = index_for(key2, 24);
    assert!(runtime.request(key2, Arc::clone(&index2)));
    let serving = wait_lookup(&runtime, &key2, |l| matches!(l, MapLookup::Ready(_))).await;
    assert!(matches!(serving, MapLookup::Ready(_)));
    let snapshot2 = wait_ready(&runtime, &key2).await;
    assert!(snapshot2.generation >= snapshot.generation);
    assert!(experience.counters().map_updates >= 1);
    assert!(experience.counters().map_builds >= 1);

    // Scope close drops the generation and the accounted bytes.
    runtime.drop_scope(key2.scope);
    assert!(matches!(runtime.lookup(&key2), MapLookup::Missing));
    assert_eq!(runtime.cached_bytes(), 0);
    assert_eq!(experience.counters().map_bytes, 0);

    // Worker panic: the supervisor aborts the in-flight build, degrades the layer, restarts.
    runtime.inject_worker_fault();
    let key3 = key_at(3);
    let index3 = index_for(key3, 24);
    assert!(runtime.request(key3, Arc::clone(&index3)));
    wait_lookup(&runtime, &key3, |l| matches!(l, MapLookup::Failed)).await;
    assert_eq!(experience.layer_state_name(LAYER), "degraded");
    assert!(experience.counters().map_failures >= 1);
    let mut requested = false;
    for _ in 0..100 {
        if runtime.request(key3, Arc::clone(&index3)) {
            requested = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(requested, "retry after worker restart");
    let _ = wait_ready(&runtime, &key3).await;
    assert_eq!(experience.layer_state_name(LAYER), "ready");

    // Deadline: a build with an already-expired deadline fails closed.
    runtime.drop_scope(key3.scope);
    let key4 = key_at(4);
    let index4 = index_for(key4, 24);
    assert!(
        runtime.request_with_deadline(
            key4,
            Arc::clone(&index4),
            Instant::now()
                .checked_sub(Duration::from_millis(1))
                .expect("recent instant")
        )
    );
    let failed = wait_lookup(&runtime, &key4, |l| matches!(l, MapLookup::Failed)).await;
    assert!(matches!(failed, MapLookup::Failed));
    assert!(experience.counters().map_failures >= 2);

    // Privacy revocation clears the cache and degrades the layer without serving.
    let key5 = key_at(5);
    let index5 = index_for(key5, 24);
    assert!(runtime.request(key5, Arc::clone(&index5)));
    let _ = wait_ready(&runtime, &key5).await;
    runtime.revoked();
    assert!(matches!(runtime.lookup(&key5), MapLookup::Missing));
    assert_eq!(runtime.cached_bytes(), 0);
    assert_eq!(experience.counters().map_bytes, 0);
    assert_eq!(experience.layer_state_name(LAYER), "degraded");

    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn debounced_updates_coalesce_latest_wins_and_keep_serving_snapshot() {
    let settings = cfg();
    let (experience, _exp_rx) = ExperienceRuntime::from_experimental(&settings, None);
    let (runtime, rx) = MapRuntime::from_experimental(&settings, experience.clone());
    let rx = rx.expect("runner");
    let token = CancellationToken::new();
    let handle = tokio::spawn(run_worker_supervised(runtime.clone(), rx, token.clone()));
    let key1 = key_at(1);
    let index1 = index_entries(key1, &base_entries());
    assert!(runtime.request(key1, index1));
    let old = wait_ready(&runtime, &key1).await;
    assert_eq!(experience.counters().map_builds, 1);
    assert_eq!(experience.counters().map_updates, 0);

    let key2 = key_at(2);
    let key3 = key_at(3);
    let key4 = key_at(4);
    let mut changed = base_entries();
    changed[0].1 = -0.8;
    changed[0].2 = -0.3;
    assert!(runtime.request(key2, index_entries(key2, &base_entries())));
    assert!(runtime.request(key3, index_entries(key3, &changed)));
    assert!(runtime.request(key4, index_entries(key4, &changed)));
    // While the 500 ms debounce runs, the latest key serves the previous generation unchanged.
    let lookup = runtime.lookup(&key4);
    match lookup {
        MapLookup::Ready(serving) => {
            assert_eq!(serving.key, key1);
            assert_eq!(serving.generation, old.generation);
            assert!(Arc::ptr_eq(&serving.map, &old.map));
        }
        MapLookup::Pending
        | MapLookup::Fallback(_)
        | MapLookup::Failed
        | MapLookup::Missing
        | MapLookup::Disabled => {
            panic!("expected serving snapshot during debounce, got {lookup:?}")
        }
    }
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        experience.counters().map_updates,
        0,
        "debounced update not dispatched yet"
    );
    match runtime.lookup(&key4) {
        MapLookup::Ready(serving) => assert_eq!(serving.key, key1),
        MapLookup::Pending
        | MapLookup::Fallback(_)
        | MapLookup::Failed
        | MapLookup::Missing
        | MapLookup::Disabled => panic!("serving snapshot must remain during debounce"),
    }
    let updated = wait_ready(&runtime, &key4).await;
    assert_eq!(updated.key, key4);
    assert!(updated.generation > old.generation);
    assert_eq!(experience.counters().map_updates, 1, "one coalesced update");
    assert_eq!(experience.counters().map_builds, 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        experience.counters().map_updates,
        1,
        "no trailing duplicate update"
    );
    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn anchored_update_reports_moved_kept_inserted_removed() {
    let settings = cfg();
    let (experience, _exp_rx) = ExperienceRuntime::from_experimental(&settings, None);
    let (runtime, rx) = MapRuntime::from_experimental(&settings, experience.clone());
    let rx = rx.expect("runner");
    let token = CancellationToken::new();
    let handle = tokio::spawn(run_worker_supervised(runtime.clone(), rx, token.clone()));
    let key1 = key_at(1);
    let base = base_entries();
    assert!(runtime.request(key1, index_entries(key1, &base)));
    let _old = wait_ready(&runtime, &key1).await;

    let key2 = key_at(2);
    let mut entries: Vec<(u64, f32, f32)> = Vec::new();
    for &(id, x, y) in &base[..23] {
        if id == 0 {
            entries.push((id, -x, -y)); // strong move across clusters
        } else {
            entries.push((id, x, y));
        }
    }
    entries.push((100, -0.8, 0.3)); // new target replaces removed id 23
    assert!(runtime.request(key2, index_entries(key2, &entries)));
    let updated = wait_ready(&runtime, &key2).await;
    let stats = updated.update_stats().expect("anchored update stats");
    assert_eq!(stats.removed, 1, "dropped target counted");
    assert_eq!(stats.inserted, 1, "new target counted");
    assert_eq!(
        stats.moved + stats.kept,
        23,
        "all mapped targets classified"
    );
    assert!(stats.moved >= 1, "strongly changed target moved: {stats:?}");
    assert!(stats.kept >= 1, "stable targets kept: {stats:?}");
    assert_eq!(updated.map().item_count(), 24);
    assert_eq!(experience.counters().map_updates, 1);
    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn update_deadline_timeout_keeps_serving_snapshot_at_d512() {
    let settings = cfg();
    let (experience, _exp_rx) = ExperienceRuntime::from_experimental(&settings, None);
    let (runtime, rx) = MapRuntime::from_experimental(&settings, experience.clone());
    let rx = rx.expect("runner");
    let token = CancellationToken::new();
    let handle = tokio::spawn(run_worker_supervised(runtime.clone(), rx, token.clone()));
    let key1 = key_at(1);
    assert!(runtime.request(key1, index_entries(key1, &base_entries())));
    let old = wait_ready(&runtime, &key1).await;
    assert_eq!(old.map().dim(), 512);

    let key2 = key_at(2);
    let mut changed = base_entries();
    changed[0].1 = -0.8;
    changed[0].2 = -0.3;
    assert!(runtime.request_with_deadline(
        key2,
        index_entries(key2, &changed),
        Instant::now() + super::MAP_DEBOUNCE + Duration::from_nanos(1),
    ));
    let lookup = wait_lookup(&runtime, &key2, |l| {
        matches!(l, MapLookup::Ready(snapshot) if snapshot.key == key1)
            && experience.counters().map_failures >= 1
    })
    .await;
    match lookup {
        MapLookup::Ready(serving) => {
            assert_eq!(serving.key, key1);
            assert_eq!(serving.generation, old.generation);
            assert!(Arc::ptr_eq(&serving.map, &old.map));
        }
        MapLookup::Pending
        | MapLookup::Fallback(_)
        | MapLookup::Failed
        | MapLookup::Missing
        | MapLookup::Disabled => {
            panic!("serving snapshot must survive update timeout")
        }
    }
    assert!(experience.counters().map_failures >= 1);
    assert_eq!(experience.counters().map_updates, 0);
    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn small_data_returns_explicit_fallback_with_zero_map_bytes() {
    let settings = cfg();
    let (experience, _exp_rx) = ExperienceRuntime::from_experimental(&settings, None);
    let (runtime, rx) = MapRuntime::from_experimental(&settings, experience.clone());
    let rx = rx.expect("runner");
    let token = CancellationToken::new();
    let handle = tokio::spawn(run_worker_supervised(runtime.clone(), rx, token.clone()));
    let key = key_at(7);
    let index = index_for(key, 3);
    assert!(runtime.request(key, Arc::clone(&index)));
    let lookup = wait_lookup(&runtime, &key, |l| matches!(l, MapLookup::Fallback(_))).await;
    assert!(matches!(
        lookup,
        MapLookup::Fallback(gorca_map::MapFallback::SmallData { items: 3, .. })
    ));
    assert_eq!(runtime.cached_bytes(), 0);
    assert_eq!(experience.counters().map_bytes, 0);
    assert_eq!(experience.layer_state_name(LAYER), "ready");
    token.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}
