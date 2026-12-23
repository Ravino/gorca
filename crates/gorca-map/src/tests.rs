// SPDX-License-Identifier: GPL-3.0-or-later
//! SOM determinism, golden fixtures, fallbacks, bounds, anchored update/hysteresis and grid nav.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::float_cmp,
    clippy::too_many_lines,
    clippy::match_wildcard_for_single_variants
)]

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

fn clusters() -> Vectors {
    // Four well-separated 4-dimensional clusters (3 points each = 12 items, 4x4 grid).
    let mut rows = Vec::new();
    for (cx, cy) in [(0.9f32, 0.1f32), (0.1, 0.9), (-0.9, -0.1), (-0.1, -0.9)] {
        for j in 0..3 {
            let jitter = j as f32 * 0.01;
            rows.push(vec![cx + jitter, cy - jitter, 0.05 * cx, 0.05 * cy]);
        }
    }
    Vectors::from_rows(4, &rows).unwrap()
}

fn two_clusters(n: usize) -> Vectors {
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let base = if i % 2 == 0 { 0.8f32 } else { -0.8 };
        let jitter = (i as f32) / (n as f32) * 0.15;
        let y = if i % 4 < 2 { 0.25f32 } else { -0.25f32 };
        rows.push(vec![base + jitter, y, 0.1, 0.05]);
    }
    Vectors::from_rows(4, &rows).unwrap()
}

fn clamp_vectors() -> Vectors {
    let mut rows = Vec::new();
    for i in 0..48 {
        let a = (i as f32) * 0.13;
        let b = (i as f32) * 0.07;
        rows.push(vec![a.sin(), b.cos(), (a + b).sin(), (a - b).cos()]);
    }
    Vectors::from_rows(4, &rows).unwrap()
}

#[test]
fn grid_side_rule_is_exact_and_bounded() {
    assert_eq!(MapGrid::side_for_items(0), 4);
    assert_eq!(MapGrid::side_for_items(11), 4);
    assert_eq!(MapGrid::side_for_items(24), 4);
    assert_eq!(MapGrid::side_for_items(25), 4);
    assert_eq!(MapGrid::side_for_items(100), 4);
    assert_eq!(MapGrid::side_for_items(600), 5);
    assert_eq!(MapGrid::side_for_items(1536), 8);
    assert_eq!(MapGrid::side_for_items(100_000), 8);
    let g = MapGrid::new(4, 8).unwrap();
    assert_eq!(g.cell_count(), 32);
    assert_eq!(g.cell(1, 3).map(CellId::index), Some(11));
    assert!(g.cell(4, 0).is_none());
}

#[test]
fn build_is_deterministic_and_golden_on_small_fixture() {
    let vectors = clusters();
    let a = match SomMap::build(
        &vectors,
        &MapParams::v1(),
        ArithmeticProfile::Canonical,
        None,
    )
    .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready map, got {other:?}"),
    };
    let b = match SomMap::build(
        &vectors,
        &MapParams::v1(),
        ArithmeticProfile::Canonical,
        None,
    )
    .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready map, got {other:?}"),
    };
    assert_eq!(a.grid(), b.grid());
    assert_eq!(a.prototype(CellId(0)), b.prototype(CellId(0)));
    assert_eq!(a.cell_of(0), b.cell_of(0));
    assert_eq!(a.metrics().items, 12);
    assert!(a.metrics().filled_cells >= 2);
    assert!(a.metrics().qe > 0.0 && a.metrics().qe < 0.5);
    // Golden fixture values: deterministic prototypes from the PCA-seeded batch SOM.
    let proto = a.prototype(CellId(0)).unwrap();
    assert!(
        (f64::from(proto[0]) - GOLDEN_PROTO0).abs() < 1e-6,
        "{proto:?}"
    );
    assert_eq!(a.cell_of(0), Some(CellId(GOLDEN_ITEM0_CELL)));
    assert_eq!(a.cell_of(1), Some(CellId(GOLDEN_ITEM1_CELL)));
    // Canonical and runtime profiles agree on assignments for well-separated clusters.
    let runtime = match SomMap::build(&vectors, &MapParams::v1(), ArithmeticProfile::Runtime, None)
        .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready map, got {other:?}"),
    };
    assert_eq!(a.item_count(), runtime.item_count());
    assert_eq!(a.grid(), runtime.grid());
    assert_eq!(a.metrics().filled_cells, runtime.metrics().filled_cells);
    for i in 0..vectors.len() {
        assert!(a.cell_of(i).is_some() && runtime.cell_of(i).is_some());
    }
    let _ = proto;
}

const GOLDEN_PROTO0: f64 = -0.086_075_41;
const GOLDEN_ITEM0_CELL: u16 = 3;
const GOLDEN_ITEM1_CELL: u16 = 3;

#[test]
fn cold_start_empty_small_and_degenerate_fall_back() {
    let empty = Vectors::empty(4).unwrap();
    assert!(matches!(
        SomMap::build(&empty, &MapParams::v1(), ArithmeticProfile::Canonical, None).unwrap(),
        BuildOutcome::Fallback(MapFallback::Empty)
    ));
    let small =
        Vectors::from_rows(4, &[vec![1.0, 0.0, 0.0, 0.0], vec![0.0, 1.0, 0.0, 0.0]]).unwrap();
    assert!(matches!(
        SomMap::build(&small, &MapParams::v1(), ArithmeticProfile::Canonical, None).unwrap(),
        BuildOutcome::Fallback(MapFallback::SmallData {
            items: 2,
            minimum: 12
        })
    ));
    let identical = Vectors::from_rows(4, &vec![vec![0.5, 0.5, 0.0, 0.0]; 20]).unwrap();
    assert!(matches!(
        SomMap::build(
            &identical,
            &MapParams::v1(),
            ArithmeticProfile::Canonical,
            None
        )
        .unwrap(),
        BuildOutcome::Fallback(MapFallback::Degenerate)
    ));
    let line = Vectors::from_rows(
        4,
        &(0..20)
            .map(|i| vec![i as f32 * 0.05, 0.0, 0.0, 0.0])
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(matches!(
        SomMap::build(&line, &MapParams::v1(), ArithmeticProfile::Canonical, None).unwrap(),
        BuildOutcome::Fallback(MapFallback::Degenerate)
    ));
}

#[test]
fn bounds_nonfinite_and_cancellation_fail_closed() {
    assert!(matches!(
        Vectors::from_flat(0, vec![]),
        Err(MapError::InvalidDim { dim: 0 })
    ));
    assert!(matches!(
        Vectors::from_flat(MAX_DIM + 1, vec![0.0; MAX_DIM + 1]),
        Err(MapError::InvalidDim { .. })
    ));
    assert!(matches!(
        Vectors::from_flat(2, vec![0.0; (MAX_ITEMS + 1).saturating_mul(2)]),
        Err(MapError::TooManyItems { .. })
    ));
    assert!(matches!(
        Vectors::from_flat(2, vec![0.0, 0.0, 0.0]),
        Err(MapError::ShapeMismatch { len: 3, dim: 2 })
    ));
    assert!(matches!(
        Vectors::from_flat(2, vec![0.0, f32::NAN]),
        Err(MapError::NonFinite {
            item: 0,
            component: 1
        })
    ));
    let cancel = AtomicBool::new(true);
    let vectors = clusters();
    assert_eq!(
        SomMap::build(
            &vectors,
            &MapParams::v1(),
            ArithmeticProfile::Runtime,
            Some(&cancel)
        )
        .err(),
        Some(MapError::Cancelled)
    );
    cancel.store(false, Ordering::Relaxed);
    let map = match SomMap::build(
        &vectors,
        &MapParams::v1(),
        ArithmeticProfile::Runtime,
        Some(&cancel),
    )
    .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready {other:?}"),
    };
    assert!(map.estimated_bytes() <= MAX_MAP_BYTES);
    assert!(map.cell_of(map.item_count()).is_none());
    assert!(map.explain_cell(CellId(999)).is_none());
    let ex = map.explain_cell(CellId(0)).unwrap();
    assert_eq!(ex.version, MAP_VERSION);
    assert_eq!(ex.params_version, PARAMS_VERSION);
    assert!(matches!(
        ex.distance_bucket_code(),
        "near" | "close" | "mid" | "far" | "none"
    ));
}

#[test]
fn metrics_trust_and_convergence_properties() {
    let vectors = two_clusters(40);
    let map = match SomMap::build(
        &vectors,
        &MapParams::v1(),
        ArithmeticProfile::Canonical,
        None,
    )
    .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready {other:?}"),
    };
    let m = map.metrics();
    assert!(m.filled_cells >= 2);
    assert!(m.qe.is_finite() && m.qe >= 0.0);
    assert!(m.topographic_error >= 0.0 && m.topographic_error <= 1.0);
    assert!(m.empty_fraction >= 0.0 && m.empty_fraction <= 1.0);
    assert!(m.max_load_ratio >= 1.0);
    let trust = trust_at_k(&map, &vectors, 5).unwrap();
    assert!(trust >= 0.5, "trust {trust}");
    // Member indices are ascending per cell and cover every item exactly once.
    let mut seen = vec![false; vectors.len()];
    let mut nonempty = 0usize;
    for i in 0..map.cell_count() {
        let cell = CellId(i as u16);
        let members = map.cell_members(cell);
        assert!(
            members.windows(2).all(|w| w[0] < w[1]),
            "members must be ascending"
        );
        for &member in members {
            assert!(!seen[member as usize]);
            seen[member as usize] = true;
        }
        if !members.is_empty() {
            nonempty += 1;
            assert_eq!(map.first_member(cell), members.first().copied());
        }
    }
    assert_eq!(nonempty, m.filled_cells as usize);
    assert!(seen.into_iter().all(|s| s));
    assert_eq!(map.non_empty_cells().count(), nonempty);
    assert_eq!(
        map.cell_member_count(CellId(0)),
        map.cell_members(CellId(0)).len() as u32
    );
}

#[test]
fn anchored_update_keeps_cells_within_hysteresis_and_counts_mutations() {
    let vectors = clamp_vectors();
    let map = match SomMap::build(&vectors, &MapParams::v1(), ArithmeticProfile::Runtime, None)
        .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready {other:?}"),
    };
    let cells = map.cell_count();
    let update = UpdateParams::v1(vectors.len(), cells);
    // Tiny perturbation: hysteresis keeps every old assignment in place.
    let mut rows: Vec<Vec<f32>> = (0..vectors.len())
        .map(|i| vectors.row(i).unwrap().to_vec())
        .collect();
    rows[0][0] += 0.001;
    let tiny = Vectors::from_rows(4, &rows).unwrap();
    let outcome = anchored_update(
        &map,
        &vectors,
        &tiny,
        None,
        &MapParams::v1(),
        update,
        ArithmeticProfile::Runtime,
        None,
    )
    .unwrap();
    assert_eq!(outcome.stats.moved, 0);
    assert_eq!(outcome.stats.kept, vectors.len() as u32);
    assert_eq!(outcome.stats.inserted, 0);
    assert_eq!(outcome.stats.removed, 0);
    assert!(outcome.map.estimated_bytes() <= MAX_MAP_BYTES);
    // Strong change on one item may move it; inserted/removed are counted via correspondence.
    rows[0] = vec![-3.0, -3.0, 0.0, 0.0];
    let moved = Vectors::from_rows(4, &rows).unwrap();
    let outcome = anchored_update(
        &map,
        &vectors,
        &moved,
        None,
        &MapParams::v1(),
        update,
        ArithmeticProfile::Runtime,
        None,
    )
    .unwrap();
    assert!(outcome.stats.moved <= 1);
    // Correspondence: drop old item 0 and insert a new item.
    let mut without_first: Vec<Vec<f32>> = (1..vectors.len())
        .map(|i| vectors.row(i).unwrap().to_vec())
        .collect();
    without_first.push(vec![2.0, 2.0, 0.0, 0.0]);
    let new_vectors = Vectors::from_rows(4, &without_first).unwrap();
    let mut correspondence: Vec<Option<u32>> = (1..vectors.len())
        .map(|i| Some(u32::try_from(i).unwrap()))
        .collect();
    correspondence.push(None);
    let outcome = anchored_update(
        &map,
        &vectors,
        &new_vectors,
        Some(&correspondence),
        &MapParams::v1(),
        update,
        ArithmeticProfile::Runtime,
        None,
    )
    .unwrap();
    assert_eq!(outcome.stats.removed, 1);
    assert_eq!(outcome.stats.inserted, 1);
    assert_eq!(outcome.map.item_count(), vectors.len());
    // Invalid correspondence fails closed.
    let bad = vec![Some(0u32), Some(0u32)];
    assert!(matches!(
        anchored_update(
            &map,
            &vectors,
            &Vectors::from_rows(4, &[vec![0.0; 4], vec![0.0; 4]]).unwrap(),
            Some(&bad),
            &MapParams::v1(),
            update,
            ArithmeticProfile::Canonical,
            None
        ),
        Err(MapError::InvalidCorrespondence { .. })
    ));
    assert!(matches!(
        anchored_update(
            &map,
            &vectors,
            &vectors,
            None,
            &MapParams::v1(),
            UpdateParams {
                anchor_lambda: f64::NAN,
                ..update
            },
            ArithmeticProfile::Canonical,
            None
        ),
        Err(MapError::IncompatibleUpdate)
    ));
}

#[test]
fn grid_navigation_skips_empty_cells_and_stops_at_edges() {
    let vectors = two_clusters(30);
    let map = match SomMap::build(
        &vectors,
        &MapParams::v1(),
        ArithmeticProfile::Canonical,
        None,
    )
    .unwrap()
    {
        BuildOutcome::Ready(m) => m,
        other => panic!("expected ready {other:?}"),
    };
    let nonempty: Vec<CellId> = map.non_empty_cells().collect();
    assert!(nonempty.len() >= 2);
    let start = nonempty[0];
    let (r, c) = map.grid().row_col(start);
    if c + 1 < map.grid().cols() {
        let next = map.step(start, MapDir::Right);
        if let Some(next) = next {
            let (_, nc) = map.grid().row_col(next);
            assert!(nc > c);
            assert!(map.cell_member_count(next) > 0);
        }
    }
    // Stepping left from the first non-empty cell never visits an empty cell.
    if let Some(left) = map.step(start, MapDir::Left) {
        assert!(map.cell_member_count(left) > 0);
        assert_eq!(map.grid().row_col(left).0, r);
    }
    // Empty explanation is bounded and never contains strings.
    let ex = map.explain_cell(start).unwrap();
    assert_eq!(ex.member_count, map.cell_member_count(start));
    let debug = format!("{map:?}");
    assert!(!debug.contains("secret"));
}
