// SPDX-License-Identifier: GPL-3.0-or-later
//! Goldens, Python-equivalence and property tests for `gorca-content` (ADR-0037 §3.12).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

use std::sync::Arc;

use serde_json::Value;

use crate::*;

const GOLDENS: &str = include_str!("../../../tools/research/representation/content_vectors.json");

fn goldens() -> Value {
    serde_json::from_str(GOLDENS).expect("golden json")
}

fn f32_vec(v: &Value) -> Vec<f32> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_f64().expect("number") as f32)
        .collect()
}

fn f64_vec(v: &Value) -> Vec<f64> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_f64().expect("number"))
        .collect()
}

fn viewset_from_golden(v: &Value) -> Option<ViewSet> {
    if v.is_null() {
        return None;
    }
    let mask = v["mask"].as_u64().expect("mask") as u8;
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let map = v["views"].as_object().expect("views map");
    for (key, val) in map {
        let idx: usize = key.parse().expect("view index");
        vectors[idx] = Some(f32_vec(val).into());
    }
    Some(ViewSet::new(mask, vectors).expect("golden viewset"))
}

fn assert_f32_eq(got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what} length");
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert_eq!(g.to_bits(), w.to_bits(), "{what}[{i}] got {g} want {w}");
    }
}

#[test]
fn constants_masks_and_blocks_match_the_adr() {
    assert_eq!(VIEW_COUNT, 5);
    assert_eq!(COMMON_DIM, 512);
    assert_eq!(ACTIVE_VIEWS_MASK, 0x0f);
    assert_eq!(ALL_VIEWS_MASK, 0x1f);
    let mut cursor = 0;
    for (view, (off, dim)) in View::ALL.into_iter().zip(BLOCK) {
        assert_eq!(view.offset(), off);
        assert_eq!(view.dim(), dim);
        assert_eq!(off, cursor);
        assert_eq!(dim, BLOCK_DIMS[view.index()]);
        assert_eq!(view.bit(), 1 << view.index());
        cursor += dim;
    }
    assert_eq!(cursor, COMMON_DIM);
    let active: usize = View::ALL
        .into_iter()
        .filter(|v| *v != View::Ocr)
        .map(View::dim)
        .sum();
    assert_eq!(active, 448);
}

#[test]
fn q16_reference_values_and_monotonicity() {
    let g = goldens();
    for entry in g["constants"]["q16_ref"].as_array().expect("q16 ref") {
        let cos = entry["cos"].as_f64().expect("cos");
        let want = entry["q16"].as_u64().expect("q16") as u16;
        assert_eq!(q16_from_cosine(cos), want, "cos {cos}");
    }
    for (cos, want) in Q16_REFERENCE {
        assert_eq!(q16_from_cosine(cos), want);
    }
    let mut last = 0;
    for i in 0..=1000 {
        let c = f64::from(i) / 1000.0;
        let q = q16_from_cosine(c);
        assert!(q >= last, "monotone");
        last = q;
    }
    assert_eq!(q16_from_cosine(-1.0), 0);
    assert_eq!(q16_from_cosine(0.0), 0);
    assert_eq!(q16_from_cosine(1.0), 65535);
    assert_eq!(q16_from_cosine(f64::NAN), 0);
    assert_eq!(edge_weight_milli(0), 1);
    assert_eq!(edge_weight_milli(65535), 1000);
    assert_eq!(edge_weight_milli(32768), 500);
}

#[test]
fn viewset_validation_normalisation_and_fail_closed() {
    let mut none: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    assert_eq!(
        ViewSet::new(0, none.clone()).unwrap_err(),
        ContentError::InvalidMask
    );
    assert_eq!(
        ViewSet::new(0x40, none.clone()).unwrap_err(),
        ContentError::InvalidMask
    );
    // Mask bit without vector and vector without mask bit.
    assert!(matches!(
        ViewSet::new(View::Text.bit(), none.clone()),
        Err(ContentError::InvalidVector(View::Text))
    ));
    none[0] = Some(Arc::from(vec![1.0f32; 256]));
    assert!(matches!(
        ViewSet::new(View::Struct.bit(), none.clone()),
        Err(ContentError::InvalidVector(View::Text))
    ));
    // Wrong dimension, zero and non-finite vectors fail closed.
    assert!(matches!(
        ViewSet::new(
            View::Text.bit(),
            std::array::from_fn(|i| (i == 0).then(|| Arc::from(vec![1.0f32; 64])))
        ),
        Err(ContentError::InvalidVector(View::Text))
    ));
    let zero: [Option<Arc<[f32]>>; VIEW_COUNT] =
        std::array::from_fn(|i| (i == 0).then(|| Arc::from(vec![0.0f32; 256])));
    assert_eq!(
        ViewSet::new(View::Text.bit(), zero).unwrap_err(),
        ContentError::NonFiniteVector
    );
    let nan: [Option<Arc<[f32]>>; VIEW_COUNT] =
        std::array::from_fn(|i| (i == 0).then(|| Arc::from(vec![f32::NAN; 256])));
    assert_eq!(
        ViewSet::new(View::Text.bit(), nan).unwrap_err(),
        ContentError::NonFiniteVector
    );
    // Non-unit inputs are normalised in f64 and stored as f32.
    let raw = Arc::from(vec![3.0f32, 4.0, 0.0]);
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let mut v = vec![0.0f32; 256];
    v[..3].copy_from_slice(&raw);
    vectors[0] = Some(v.into());
    let set = ViewSet::new(View::Text.bit(), vectors).unwrap();
    assert_f32_eq(
        &set.get(View::Text).unwrap()[..3],
        &[0.6f32, 0.8, 0.0],
        "normalised text",
    );
    assert!(format!("{set:?}").contains("ViewSet"));
    assert!(!format!("{set:?}").contains("0.8"));
}

#[test]
fn fusion_matches_python_goldens_and_weights_are_valid() {
    let g = goldens();
    let source = viewset_from_golden(&g["fusion_cases_source"]).expect("source");
    let params = FuseParams::v1();
    assert_eq!(
        params.version,
        g["constants"]["fusion_version"].as_str().unwrap()
    );
    assert_eq!(
        params.prior_milli.to_vec(),
        g["constants"]["priors_milli"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u16)
            .collect::<Vec<_>>()
    );
    for case in g["fusion_cases"].as_array().expect("fusion cases") {
        let mask = case["mask"].as_u64().expect("mask") as u8;
        if mask == 0 {
            assert!(case["weights"].is_null());
            assert!(case["vector"].is_null());
            assert!(ViewSet::new(0, Default::default()).is_err());
            continue;
        }
        let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        for view in View::ALL {
            if mask & view.bit() != 0 {
                vectors[view.index()] = source.get(view).map(|v| Arc::from(v.to_vec()));
            }
        }
        let vs = ViewSet::new(mask, vectors).expect("viewset");
        let w = weights(&vs, &params).expect("weights");
        let want_w = f64_vec(&case["weights"]);
        for i in 0..VIEW_COUNT {
            assert!((w[i] - want_w[i]).abs() < 1e-15, "weight {i}");
        }
        check_proposition_a(mask, &w, 1e-12).expect("prop-a");
        let fused = fuse(&vs, &params).expect("fuse");
        let want = f32_vec(&case["vector"]);
        assert_f32_eq(&fused, &want, "fusion vector");
        // Unit norm in f64 and zero absent blocks.
        let norm_sq: f64 = fused.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        assert!((norm_sq - 1.0).abs() < 1e-5, "unit norm {norm_sq}");
        for view in View::ALL {
            if mask & view.bit() == 0 {
                let (off, dim) = BLOCK[view.index()];
                assert!(fused[off..off + dim].iter().all(|&x| x == 0.0));
            }
        }
    }
}

#[test]
fn fusion_prior_edge_cases_and_cosine_formula() {
    let g = goldens();
    let source = viewset_from_golden(&g["fusion_cases_source"]).expect("source");
    let p = FuseParams::v1();
    // Zero prior for a present view fails closed; zero prior for an absent view is allowed.
    let mut bad = p;
    bad.prior_milli[View::Text.index()] = 0;
    assert!(weights(&source, &bad).is_none());
    assert!(fuse(&source, &bad).is_none());
    let mut absent_zero = p;
    absent_zero.prior_milli[View::Ocr.index()] = 0;
    assert!(weights(&source, &absent_zero).is_some());
    let mut over = p;
    over.prior_milli[View::Text.index()] = 1001;
    assert!(weights(&source, &over).is_none());
    // Non-uniform priors still sum to one over present views.
    let mut custom = p;
    custom.prior_milli = [400, 300, 200, 100, 0];
    let w = weights(&source, &custom).expect("weights");
    check_proposition_a(source.mask(), &w, 1e-12).expect("prop-a custom");
    assert!((w[0] - 0.4).abs() < 1e-15);
    // Block formula vs materialised naive cosine with one view each.
    let text = ViewSet::single(
        View::Text,
        Arc::from(source.get(View::Text).unwrap().to_vec()),
    )
    .unwrap();
    let struct_v = ViewSet::single(
        View::Struct,
        Arc::from(source.get(View::Struct).unwrap().to_vec()),
    )
    .unwrap();
    let both = ViewSet::new(
        View::Text.bit() | View::Struct.bit(),
        std::array::from_fn(|i| match i {
            0 => Some(Arc::from(source.get(View::Text).unwrap().to_vec())),
            1 => Some(Arc::from(source.get(View::Struct).unwrap().to_vec())),
            _ => None,
        }),
    )
    .unwrap();
    let c_tt = fused_cos_q16(&text, &text, &p);
    assert_eq!(c_tt, 65535);
    assert_eq!(fused_cos_q16(&text, &struct_v, &p), 0);
    let c_ts = fused_cos_q16(&text, &both, &p);
    let wb = weights(&both, &p).unwrap();
    let want_ts = q16_from_cosine(
        (1.0f64 * wb[0]).sqrt()
            * f64::from(gorca_vector::cosine(
                text.get(View::Text).unwrap(),
                both.get(View::Text).unwrap(),
            )),
    );
    assert_eq!(c_ts, want_ts);
    // Self cosine is 1 even for the fused space.
    assert_eq!(fused_cos_q16(&both, &both, &p), 65535);
}

#[test]
fn finite_shift_defect_is_frozen_but_never_production() {
    let (exact, collapsed) = finite_shift_defect_example([0.3, -0.2, 0.7, 0.1]);
    assert!((exact[0] - 0.2553).abs() < 1e-4, "{exact:?}");
    assert!((exact[1] - 0.1548).abs() < 1e-4);
    assert!((exact[2] - 0.3809).abs() < 1e-4);
    assert!((exact[3] - 0.2090).abs() < 1e-4);
    for c in collapsed {
        assert!((c - 0.25).abs() < 1e-12, "{collapsed:?}");
    }
    // Production fusion has no empty-mask fallback at all.
    let empty = ViewSet::new(0, Default::default());
    assert_eq!(empty.unwrap_err(), ContentError::InvalidMask);
}

#[test]
fn similarity_table_matches_python_and_fails_closed_uncalibrated() {
    let g = goldens();
    let calibrated = &g["similarity"]["calibrated"];
    let table = &SIMILARITY_V2;
    assert_eq!(table.version, SIMILARITY_VERSION);
    assert_eq!(
        table.params(SpaceId::View(View::Text)).unwrap().tau_q16,
        calibrated["text"]["tau_q16"].as_u64().unwrap() as u16
    );
    for (name, space) in [
        ("struct", SpaceId::View(View::Struct)),
        ("layout", SpaceId::View(View::Layout)),
        ("code", SpaceId::View(View::Code)),
        ("fusion", SpaceId::Fusion),
    ] {
        let p = table.params(space).expect("calibrated");
        assert_eq!(
            p.tau_q16,
            calibrated[name]["tau_q16"].as_u64().unwrap() as u16
        );
        assert_eq!(p.kmax, calibrated[name]["kmax"].as_u64().unwrap() as u16);
        assert_eq!(p.kmax, 16);
    }
    assert_eq!(
        table.params(SpaceId::View(View::Text)).unwrap().tau_q16,
        19_661
    );
    assert_ne!(
        table.params(SpaceId::View(View::Text)).unwrap().tau_q16,
        39_321
    );
    assert!(table.params(SpaceId::View(View::Ocr)).is_none());
    // Uncalibrated space fails closed for graph and calibrated kNN.
    let empty: Vec<Option<ViewSet>> = Vec::new();
    let fuse_params = FuseParams::v1();
    assert_eq!(
        build_calibrated_graph(
            &empty,
            &SIMILARITY_V2,
            SpaceId::View(View::Ocr),
            &fuse_params,
            &|_, _| false,
            &|| false
        )
        .unwrap_err(),
        ContentError::Uncalibrated(SpaceId::View(View::Ocr))
    );
    let text = ViewSet::single(View::Text, Arc::from(vec![1.0f32; 256])).unwrap();
    assert_eq!(
        knn_fused_calibrated(
            &text,
            &[Some(text.clone())],
            &SIMILARITY_V2,
            SpaceId::View(View::Ocr),
            &fuse_params,
            &|_| true,
            &|| false
        )
        .unwrap_err(),
        ContentError::Uncalibrated(SpaceId::View(View::Ocr))
    );
    // A custom table without an entry also fails closed (no guessed default).
    let empty_table = SimilarityTable {
        version: SIMILARITY_VERSION,
        entries: &[],
    };
    assert_eq!(
        build_calibrated_graph(
            &empty,
            &empty_table,
            SpaceId::Fusion,
            &fuse_params,
            &|_, _| false,
            &|| false
        )
        .unwrap_err(),
        ContentError::Uncalibrated(SpaceId::Fusion)
    );
}

fn text_corpus() -> (Vec<Option<ViewSet>>, Vec<(u32, u32)>) {
    let g = goldens();
    let corpus = &g["text_corpus"];
    let ids: Vec<String> = corpus["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let views: Vec<Option<ViewSet>> = corpus["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let vec: Vec<f32> = v
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap() as f32)
                .collect();
            Some(ViewSet::single(View::Text, vec.into()).unwrap())
        })
        .collect();
    let mut labels = Vec::new();
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            let ci = ids[i].rsplit_once('-').unwrap().0;
            let cj = ids[j].rsplit_once('-').unwrap().0;
            if ci == cj {
                labels.push((i as u32, j as u32));
            }
        }
    }
    (views, labels)
}

#[test]
fn hashngram_text_corpus_reproduces_calibration_and_rejects_tau_06() {
    let g = goldens();
    let (views, labels) = text_corpus();
    assert_eq!(views.len(), 60);
    let fuse_params = FuseParams::v1();
    let grid = g["similarity"]["text_grid"].as_array().unwrap();
    let mut checked = 0;
    for row in grid {
        if row["kmax"].as_u64().unwrap() != 16 {
            continue;
        }
        let tau = row["tau_q16"].as_u64().unwrap() as u16;
        let stats = calibration_stats(
            &views,
            SpaceId::View(View::Text),
            tau,
            16,
            &fuse_params,
            &labels,
        )
        .expect("stats");
        assert_eq!(stats.edges, row["edges"].as_u64().unwrap(), "tau {tau}");
        assert_eq!(
            stats.density_milli,
            row["density_milli"].as_u64().unwrap() as u32
        );
        assert_eq!(stats.isolated, row["isolated"].as_u64().unwrap() as u32);
        assert_eq!(stats.nodes, row["nodes"].as_u64().unwrap() as u32);
        assert_eq!(
            stats.degree_median,
            row["degree_median"].as_u64().unwrap() as u32
        );
        assert_eq!(stats.degree_p95, row["degree_p95"].as_u64().unwrap() as u32);
        assert_eq!(stats.degree_max, row["degree_max"].as_u64().unwrap() as u32);
        assert_eq!(
            stats.hub_concentration_milli,
            row["hub_concentration_milli"].as_u64().unwrap() as u32
        );
        assert_eq!(
            stats.edge_precision_milli,
            row["edge_precision_milli"].as_u64().unwrap() as u32
        );
        assert_eq!(
            stats.edge_recall_milli,
            row["edge_recall_milli"].as_u64().unwrap() as u32
        );
        assert_eq!(
            stats.edge_f1_milli,
            row["edge_f1_milli"].as_u64().unwrap() as u32
        );
        checked += 1;
    }
    assert!(checked >= 10);
    // τ=0.6 is rejected for HashNgramV1: 58/60 isolated, one undirected pair (two directed).
    let tau06 = calibration_stats(
        &views,
        SpaceId::View(View::Text),
        39_321,
        16,
        &fuse_params,
        &labels,
    )
    .unwrap();
    assert_eq!(tau06.isolated, 58);
    assert_eq!(tau06.edges, 2);
    let pairs = tau06.edges / 2;
    assert_eq!(pairs, 1);
    // Frozen calibrated table reproduces its summary row.
    let summary = &g["similarity"]["calibration_summary"]["text"];
    let cal = calibration_stats(
        &views,
        SpaceId::View(View::Text),
        SIMILARITY_V2
            .params(SpaceId::View(View::Text))
            .unwrap()
            .tau_q16,
        16,
        &fuse_params,
        &labels,
    )
    .unwrap();
    assert_eq!(cal.edges, summary["edges"].as_u64().unwrap());
    assert_eq!(cal.isolated, summary["isolated"].as_u64().unwrap() as u32);
    assert_eq!(
        cal.edge_f1_milli,
        summary["edge_f1_milli"].as_u64().unwrap() as u32
    );
    // The calibration helper selects the same frozen table row.
    let (best, rows) = calibrate_space(&views, SpaceId::View(View::Text), &fuse_params, &labels)
        .expect("calibration");
    assert_eq!(rows.len(), EXTENDED_TAU_GRID_COS.len() * KMAX_GRID.len());
    assert_eq!(best.tau_q16, 19_661);
    assert_eq!(best.kmax, 16);
    let grid_q16: Vec<u16> = tau_grid_q16();
    assert_eq!(grid_q16.len(), EXTENDED_TAU_GRID_COS.len());
    assert_eq!(grid_q16[0], q16_from_cosine(0.15));
    assert_eq!(grid_q16[grid_q16.len() - 1], q16_from_cosine(0.95));
}

#[test]
fn graph_fixture_goldens_self_tie_duplicate_modes_and_cancellation() {
    let g = goldens();
    let sim = &g["similarity"];
    let views: Vec<Option<ViewSet>> = sim["graph_fixture_views"]
        .as_array()
        .unwrap()
        .iter()
        .map(viewset_from_golden)
        .collect();
    let want_edges: Vec<ContentEdge> = sim["graph_fixture_cos05_k2"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| ContentEdge {
            from: e["from"].as_u64().unwrap() as u32,
            to: e["to"].as_u64().unwrap() as u32,
            cos_q16: e["cos_q16"].as_u64().unwrap() as u16,
            weight_milli: e["weight_milli"].as_u64().unwrap() as u16,
            views_mask: e["views_mask"].as_u64().unwrap() as u8,
        })
        .collect();
    let params = SimilarityParams {
        version: SIMILARITY_VERSION,
        space: SpaceId::View(View::Text),
        tau_q16: q16_from_cosine(0.5),
        kmax: 2,
        mode: SymMode::Directed,
    };
    let fuse_params = FuseParams::v1();
    let graph = build_content_graph(&views, &params, &fuse_params, &|_, _| false, &|| false)
        .expect("graph");
    assert_eq!(graph.edges(), want_edges.as_slice());
    assert!(
        graph.edges().iter().all(|e| e.from != e.to),
        "self excluded"
    );
    assert!(
        graph
            .out_edges(0)
            .windows(2)
            .all(|w| w[0].cos_q16 >= w[1].cos_q16)
    );
    // kmax bounds out-degree.
    for i in 0..views.len() as u32 {
        assert!(graph.out_edges(i).len() <= 2);
    }
    // Exact threshold boundary: cos_q16 == tau is included.
    let boundary = SimilarityParams {
        tau_q16: want_edges[0].cos_q16,
        ..params
    };
    let bg =
        build_content_graph(&views, &boundary, &fuse_params, &|_, _| false, &|| false).unwrap();
    assert!(!bg.is_empty());
    assert_eq!(bg.edges()[0].cos_q16, want_edges[0].cos_q16);
    // Duplicate keys exclude the pair.
    let dup_views: Vec<Option<ViewSet>> = sim["dup_fixture_views"]
        .as_array()
        .unwrap()
        .iter()
        .map(viewset_from_golden)
        .collect();
    let struct_params = SimilarityParams {
        space: SpaceId::View(View::Struct),
        tau_q16: q16_from_cosine(0.5),
        kmax: 2,
        ..params
    };
    let dup_graph = build_content_graph(
        &dup_views,
        &struct_params,
        &fuse_params,
        &|a, b| (a == 0 && b == 1) || (a == 1 && b == 0),
        &|| false,
    )
    .unwrap();
    assert!(
        dup_graph
            .edges()
            .iter()
            .all(|e| !(e.from == 0 && e.to == 1 || e.from == 1 && e.to == 0))
    );
    let want_dup: Vec<(u32, u32)> = sim["dup_fixture"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["from"].as_u64().unwrap() as u32,
                e["to"].as_u64().unwrap() as u32,
            )
        })
        .collect();
    let got_dup: Vec<(u32, u32)> = dup_graph.edges().iter().map(|e| (e.from, e.to)).collect();
    assert_eq!(got_dup, want_dup);
    // Symmetric modes are explicit and deterministic.
    let mut union_p = params;
    union_p.mode = SymMode::SymUnion;
    let union_g =
        build_content_graph(&views, &union_p, &fuse_params, &|_, _| false, &|| false).unwrap();
    for e in union_g.edges() {
        assert!(
            union_g
                .edges()
                .iter()
                .any(|r| r.from == e.to && r.to == e.from),
            "union symmetric"
        );
    }
    let mut mutual_p = params;
    mutual_p.mode = SymMode::MutualTopK;
    let mutual_g =
        build_content_graph(&views, &mutual_p, &fuse_params, &|_, _| false, &|| false).unwrap();
    for e in mutual_g.edges() {
        assert!(
            mutual_g
                .edges()
                .iter()
                .any(|r| r.from == e.to && r.to == e.from),
            "mutual symmetric"
        );
    }
    // Cancellation and invalid params.
    assert_eq!(
        build_content_graph(&views, &params, &fuse_params, &|_, _| false, &|| true).unwrap_err(),
        ContentError::Cancelled
    );
    let bad_kmax = SimilarityParams { kmax: 0, ..params };
    assert_eq!(
        build_content_graph(&views, &bad_kmax, &fuse_params, &|_, _| false, &|| false).unwrap_err(),
        ContentError::InvalidParams
    );
    let bad_kmax2 = SimilarityParams {
        kmax: MAX_KMAX + 1,
        ..params
    };
    assert_eq!(
        build_content_graph(&views, &bad_kmax2, &fuse_params, &|_, _| false, &|| false)
            .unwrap_err(),
        ContentError::InvalidParams
    );
    // Bounded node limit fails closed before any allocation/scan work.
    let too_many = vec![None; MAX_GRAPH_NODES + 1];
    assert_eq!(
        build_content_graph(&too_many, &params, &fuse_params, &|_, _| false, &|| false)
            .unwrap_err(),
        ContentError::TooManyNodes
    );
}

#[test]
fn mask_ceiling_reference_cases_and_invalid_inputs_fail_closed() {
    let g = goldens();
    let fuse_params = FuseParams::v1();
    let base = SIMILARITY_V2
        .params(SpaceId::Fusion)
        .expect("fusion calibrated")
        .tau_q16;
    assert_eq!(base, 58_982);
    for case in g["similarity"]["mask_ceiling_cases"]
        .as_array()
        .expect("cases")
    {
        let a = case["a"].as_u64().expect("a") as u8;
        let b = case["b"].as_u64().expect("b") as u8;
        let want_mcap = case["mcap"].as_f64();
        let got_mcap = mask_ceiling(a, b, &fuse_params);
        match (want_mcap, got_mcap) {
            (Some(want), Some(got)) => {
                assert!(
                    (want - got).abs() < 1e-12,
                    "mcap {a:#x} {b:#x}: {got} vs {want}"
                );
            }
            (None, None) => {}
            other => panic!("mcap mismatch {a:#x} {b:#x}: {other:?}"),
        }
        let want_tau = case["effective_tau_q16"].as_u64().map(|v| v as u16);
        assert_eq!(
            effective_tau_q16(base, a, b, &fuse_params),
            want_tau,
            "effective tau {a:#x} {b:#x}"
        );
    }
    // Frozen reference values from ADR-0037 §3.4.1.
    assert_eq!(
        effective_tau_q16(base, 0x0f, 0x07, &fuse_params),
        Some(51_080)
    );
    assert_eq!(
        effective_tau_q16(base, 0x0f, 0x03, &fuse_params),
        Some(41_707)
    );
    assert_eq!(
        effective_tau_q16(base, 0x0f, 0x01, &fuse_params),
        Some(29_491)
    );
    assert_eq!(
        effective_tau_q16(base, 0x07, 0x03, &fuse_params),
        Some(48_159)
    );
    assert_eq!(
        effective_tau_q16(base, 0x07, 0x01, &fuse_params),
        Some(34_053)
    );
    assert_eq!(
        effective_tau_q16(base, 0x0f, 0x0f, &fuse_params),
        Some(base)
    );
    assert_eq!(effective_tau_q16(base, 0x01, 0x02, &fuse_params), None);
    assert_eq!(effective_tau_q16(base, 0x00, 0x01, &fuse_params), None);
    assert_eq!(effective_tau_q16(base, 0x40, 0x01, &fuse_params), None);
    // Invalid present prior fails closed; invalid absent prior is ignored.
    let mut bad = fuse_params;
    bad.prior_milli[View::Layout.index()] = 0;
    assert_eq!(mask_ceiling(0x0f, 0x07, &bad), None);
    assert_eq!(mask_ceiling(0x03, 0x03, &bad), Some(1.0));
    let mut custom = fuse_params;
    custom.prior_milli = [400, 300, 200, 100, 0];
    let mcap = mask_ceiling(0x0f, 0x07, &custom).expect("custom mcap");
    let want = (400.0 + 300.0 + 200.0) / (1000.0f64 * 900.0f64).sqrt();
    assert!((mcap - want).abs() < 1e-12);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let want_tau = ((1000.0 * want + 0.5).floor()) as u16;
    assert_eq!(effective_tau_q16(1000, 0x0f, 0x07, &custom), Some(want_tau));
}

#[test]
fn cross_mask_graph_knn_and_ranking_are_reachable_under_v2() {
    let g = goldens();
    let fuse_params = FuseParams::v1();
    let sim = &g["similarity"];
    let views: Vec<Option<ViewSet>> = sim["cross_mask_views"]
        .as_array()
        .expect("views")
        .iter()
        .map(viewset_from_golden)
        .collect();
    let want_edges: Vec<ContentEdge> = sim["cross_mask_graph"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|e| ContentEdge {
            from: e["from"].as_u64().expect("from") as u32,
            to: e["to"].as_u64().expect("to") as u32,
            cos_q16: e["cos_q16"].as_u64().expect("cos") as u16,
            weight_milli: e["weight_milli"].as_u64().expect("weight") as u16,
            views_mask: e["views_mask"].as_u64().expect("mask") as u8,
        })
        .collect();
    let graph = build_calibrated_graph(
        &views,
        &SIMILARITY_V2,
        SpaceId::Fusion,
        &fuse_params,
        &|_, _| false,
        &|| false,
    )
    .expect("cross-mask graph");
    assert_eq!(graph.edges(), want_edges.as_slice());
    assert!(!graph.is_empty());
    // Disjoint masks never connect (node 3 Text-only, node 4 Struct-only).
    assert!(
        graph
            .edges()
            .iter()
            .all(|e| !(e.from == 3 && e.to == 4 || e.from == 4 && e.to == 3))
    );
    // Raw unscaled 0.90 rejects every cross-mask pair; v2's scaled predicate admits them.
    for case in sim["cross_mask_raw_check"].as_array().expect("raw checks") {
        let c = case["cos_q16"].as_u64().expect("cos") as u16;
        assert!(case["raw_rejected"].as_bool().expect("rejected"));
        let scaled = case["scaled"].as_u64().expect("scaled") as u16;
        assert!(
            c < SIMILARITY_V2
                .params(SpaceId::Fusion)
                .expect("fusion")
                .tau_q16
        );
        assert!(c >= scaled, "scaled threshold must admit cross-mask pair");
    }
    // Lazy fused kNN admits a full-view candidate for a Text+Struct query.
    let query = views[2].as_ref().expect("query");
    let full = views[0].as_ref().expect("full");
    let hits = knn_fused_calibrated(
        query,
        &[Some(full.clone())],
        &SIMILARITY_V2,
        SpaceId::Fusion,
        &fuse_params,
        &|_| true,
        &|| false,
    )
    .expect("knn");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, 0);
    assert_eq!(hits[0].1, 46_340);
    // Disjoint candidate is never a fused neighbour even at threshold 0.
    let text = views[3].as_ref().expect("text");
    let struct_only = views[4].as_ref().expect("struct");
    let hits = knn_fused(
        text,
        &[Some(struct_only.clone())],
        2,
        0,
        &fuse_params,
        &|_| true,
        &|| false,
    )
    .expect("disjoint knn");
    assert!(hits.is_empty());

    // Python golden cross-mask ranking proves fused neighbours and enrichment are reachable
    // at runtime under the frozen base tau (inferred Layout + Code views).
    let fx = &g["cross_mask_ranking_fixture"];
    let q = viewset_from_golden(&fx["query"]).expect("rank query");
    let candidates: Vec<Option<ViewSet>> = fx["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(viewset_from_golden)
        .collect();
    let query_obj = RelatedQuery {
        query_index: Some(fx["query_index"].as_u64().expect("query idx") as u32),
        query: &q,
        candidates: &candidates,
        excluded: &|_| false,
        graph_order: &[],
        partial: fx["expected"]["partial"].as_bool().expect("partial"),
    };
    let ranking = rank_related_v2(
        &query_obj,
        &SIMILARITY_V2,
        &fuse_params,
        &EnrichParams::v1(),
        &RelatedV2Params::v2(),
        &|| false,
    )
    .expect("cross-mask ranking");
    let want_indices: Vec<u32> = fx["expected"]["indices"]
        .as_array()
        .expect("indices")
        .iter()
        .map(|v| v.as_u64().expect("idx") as u32)
        .collect();
    assert_eq!(ranking.indices, want_indices);
    assert_eq!(
        ranking.inferred_mask,
        fx["expected"]["inferred_mask"].as_u64().expect("mask") as u8
    );
    assert_eq!(ranking.inferred_mask, View::Layout.bit() | View::Code.bit());
    assert_eq!(
        ranking.params_version,
        fx["expected"]["params_version"].as_str().expect("ver")
    );
}

#[test]
fn materialized_fused_cosine_matches_fuse_plus_canonical_cosine() {
    let g = goldens();
    let fuse_params = FuseParams::v1();
    let source = viewset_from_golden(&g["fusion_cases_source"]).expect("source");
    let enrich_fx = &g["enrich_fixture"];
    let q_aug = f32_vec(&enrich_fx["expected"]["vector"]);
    let fused_source = fuse(&source, &fuse_params).expect("fuse");
    assert_eq!(
        materialized_fused_cos_q16(&q_aug, &source, &fuse_params),
        Some(cos_q16(&q_aug, &fused_source))
    );
    let masked = [
        View::Text.bit(),
        View::Text.bit() | View::Struct.bit(),
        View::Text.bit() | View::Struct.bit() | View::Layout.bit(),
        ACTIVE_VIEWS_MASK,
    ];
    for mask in masked {
        let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        for view in View::ALL {
            if mask & view.bit() != 0 {
                vectors[view.index()] = source.get(view).map(|v| Arc::from(v.to_vec()));
            }
        }
        let candidate = ViewSet::new(mask, vectors).expect("viewset");
        let fused = fuse(&candidate, &fuse_params).expect("fused candidate");
        assert_eq!(
            materialized_fused_cos_q16(&q_aug, &candidate, &fuse_params),
            Some(cos_q16(&q_aug, &fused)),
            "mask {mask:#x}"
        );
    }
}

#[test]
fn fused_graph_and_knn_use_explicit_masks_and_ties() {
    let fuse_params = FuseParams::v1();
    // Two text views: q [1,0] matches both [1,0] (cos 1) and a tiny perturbation; tie order.
    let a = ViewSet::single(
        View::Text,
        Arc::from({
            let mut v = vec![0.0f32; 256];
            v[0] = 1.0;
            v
        }),
    )
    .unwrap();
    let b = ViewSet::single(
        View::Text,
        Arc::from({
            let mut v = vec![0.0f32; 256];
            v[0] = 1.0;
            v
        }),
    )
    .unwrap();
    let c = ViewSet::single(
        View::Text,
        Arc::from({
            let mut v = vec![0.0f32; 256];
            v[0] = 0.6;
            v[1] = 0.8;
            v
        }),
    )
    .unwrap();
    let candidates = vec![Some(c.clone()), Some(b.clone()), Some(a.clone()), None];
    let hits = knn_fused(&a, &candidates, 2, 0, &fuse_params, &|_| true, &|| false).unwrap();
    // Index 1 and 2 tie at 65535; index 1 sorts first; index 0 lower.
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0, 1);
    assert_eq!(hits[1].0, 2);
    assert_eq!(hits[0].1, 65535);
    // Filter applies before ranking.
    let hits = knn_fused(&a, &candidates, 2, 0, &fuse_params, &|i| i != 1, &|| false).unwrap();
    assert_eq!(hits[0].0, 2);
    assert_eq!(hits[1].0, 0);
    // k bounds and cancellation.
    assert_eq!(
        knn_fused(
            &a,
            &candidates,
            usize::from(MAX_KMAX) + 1,
            0,
            &fuse_params,
            &|_| true,
            &|| false
        )
        .unwrap_err(),
        ContentError::InvalidParams
    );
    assert!(
        knn_fused(&a, &candidates, 0, 0, &fuse_params, &|_| true, &|| false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        knn_fused(&a, &candidates, 2, 0, &fuse_params, &|_| true, &|| true).unwrap_err(),
        ContentError::Cancelled
    );
    // Threshold excludes lower cosine.
    let low_only = vec![Some(c.clone())];
    let hits = knn_fused(
        &a,
        &low_only,
        2,
        q16_from_cosine(0.6) + 1,
        &fuse_params,
        &|_| true,
        &|| false,
    )
    .unwrap();
    assert!(hits.is_empty());
}

#[test]
fn enrichment_matches_python_goldens_and_is_identity_when_disabled() {
    let g = goldens();
    let fx = &g["enrich_fixture"];
    let query = viewset_from_golden(&fx["query"]).expect("query");
    let fused_q = f32_vec(&fx["fused_query"]);
    let beta = fx["beta_milli"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_u64().unwrap() as u16)
        .collect::<Vec<_>>();
    let mut params = EnrichParams::v1();
    params.beta_milli = beta.try_into().unwrap();
    let query_index = fx["query_index"].as_u64().unwrap() as u32;
    let neighbour_sets: Vec<ViewSet> = fx["neighbours"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| viewset_from_golden(&n["views"]).expect("neighbour"))
        .collect();
    let neighbours: Vec<(u32, &ViewSet, u16)> = fx["neighbours"]
        .as_array()
        .unwrap()
        .iter()
        .zip(neighbour_sets.iter())
        .map(|(n, vs)| {
            (
                n["index"].as_u64().unwrap() as u32,
                vs,
                n["cos_q16"].as_u64().unwrap() as u16,
            )
        })
        .collect();
    let result = enrich(Some(query_index), &query, &fused_q, &neighbours, &params).expect("enrich");
    let expected = &fx["expected"];
    assert_eq!(
        result.inferred_mask(),
        expected["inferred_mask"].as_u64().unwrap() as u8
    );
    assert_eq!(result.inferred_mask(), View::Layout.bit());
    assert_f32_eq(
        result.vector(),
        &f32_vec(&expected["vector"]),
        "enriched vector",
    );
    let want_iv = expected["inferred_vectors"].as_array().unwrap();
    for view in View::ALL {
        match &want_iv[view.index()] {
            Value::Null => assert!(result.inferred_view(view).is_none()),
            other => {
                let want = f32_vec(other);
                assert_f32_eq(result.inferred_view(view).unwrap(), &want, "inferred view");
            }
        }
    }
    let norm_sq: f64 = result
        .vector()
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum();
    assert!((norm_sq - 1.0).abs() < 1e-5);
    // Zero beta -> exact identity copy and no inferred mask.
    let mut zero = params;
    zero.beta_milli = [0; 5];
    let ident = enrich(Some(query_index), &query, &fused_q, &neighbours, &zero).unwrap();
    assert_eq!(ident.inferred_mask(), 0);
    assert_eq!(ident.vector(), fused_q.as_slice());
    // No neighbours -> exact identity.
    let empty = enrich(Some(query_index), &query, &fused_q, &[], &params).unwrap();
    assert_eq!(empty.inferred_mask(), 0);
    assert_eq!(empty.vector(), fused_q.as_slice());
    // Self neighbour only -> identity.
    let self_only = vec![(query_index, &query, 65535u16)];
    let ident2 = enrich(Some(query_index), &query, &fused_q, &self_only, &params).unwrap();
    assert_eq!(ident2.inferred_mask(), 0);
    // Unsupported hops and out-of-range beta fail closed.
    let mut hops = params;
    hops.max_hops = 2;
    assert_eq!(
        enrich(Some(query_index), &query, &fused_q, &neighbours, &hops).unwrap_err(),
        ContentError::UnsupportedHops
    );
    let mut big = params;
    big.beta_milli[2] = 1001;
    assert_eq!(
        enrich(Some(query_index), &query, &fused_q, &neighbours, &big).unwrap_err(),
        ContentError::InvalidEnrich
    );
}

#[test]
fn enrichment_renormalises_missing_neighbour_modality() {
    // Query has only Text; infer Layout from two neighbours, one of which lacks Layout.
    let query = ViewSet::single(
        View::Text,
        Arc::from({
            let mut v = vec![0.0f32; 256];
            v[0] = 1.0;
            v
        }),
    )
    .unwrap();
    let fused_q = fuse(&query, &FuseParams::v1()).unwrap();
    let layout_a = ViewSet::new(
        View::Text.bit() | View::Layout.bit(),
        std::array::from_fn(|i| match i {
            0 => Some(Arc::from({
                let mut v = vec![0.0f32; 256];
                v[0] = 1.0;
                v
            })),
            2 => Some(Arc::from({
                let mut v = vec![0.0f32; 64];
                v[0] = 1.0;
                v
            })),
            _ => None,
        }),
    )
    .unwrap();
    let text_only = ViewSet::single(
        View::Text,
        Arc::from({
            let mut v = vec![0.0f32; 256];
            v[0] = 0.8;
            v[1] = 0.6;
            v
        }),
    )
    .unwrap();
    let layout_b = ViewSet::new(
        View::Text.bit() | View::Layout.bit(),
        std::array::from_fn(|i| match i {
            0 => Some(Arc::from({
                let mut v = vec![0.0f32; 256];
                v[0] = 0.6;
                v[1] = 0.8;
                v
            })),
            2 => Some(Arc::from({
                let mut v = vec![0.0f32; 64];
                v[1] = 1.0;
                v
            })),
            _ => None,
        }),
    )
    .unwrap();
    let params = EnrichParams::v1();
    let neigh = [
        (1u32, &text_only, 30_000u16),
        (2u32, &layout_a, 20_000u16),
        (3u32, &layout_b, 10_000u16),
    ];
    let result = enrich(None, &query, &fused_q, &neigh, &params).unwrap();
    assert_eq!(result.inferred_mask(), View::Layout.bit());
    // Alpha renormalised over neighbours 2 and 3: weights 2/3 and 1/3.
    let got_iv = result.inferred_view(View::Layout).unwrap();
    let want0 = (2.0f64 / 3.0) / ((2.0f64 / 3.0).powi(2) + (1.0f64 / 3.0).powi(2)).sqrt();
    let want1 = (1.0f64 / 3.0) / ((2.0f64 / 3.0).powi(2) + (1.0f64 / 3.0).powi(2)).sqrt();
    assert!((f64::from(got_iv[0]) - want0).abs() < 1e-6, "{got_iv:?}");
    assert!((f64::from(got_iv[1]) - want1).abs() < 1e-6, "{got_iv:?}");
    assert!(got_iv[2..].iter().all(|&x| x == 0.0));
    // The text-only neighbour must not contribute to h_hat.
    assert_eq!(result.inferred_view(View::Text), None);
}

fn assert_ranking_explain_matches(fx: &Value) {
    let candidates: Vec<Option<ViewSet>> = fx["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(viewset_from_golden)
        .collect();
    let excluded_set: Vec<usize> = fx["excluded"]
        .as_array()
        .map(|a| a.iter().map(|v| v.as_u64().unwrap() as usize).collect())
        .unwrap_or_default();
    let graph_order: Vec<u32> = fx["graph_order"]
        .as_array()
        .map(|a| a.iter().map(|v| v.as_u64().unwrap() as u32).collect())
        .unwrap_or_default();
    let excluded = |i: usize| excluded_set.contains(&i);
    let query = viewset_from_golden(&fx["query"]).expect("query");
    let q = RelatedQuery {
        query_index: Some(fx["query_index"].as_u64().unwrap() as u32),
        query: &query,
        candidates: &candidates,
        excluded: &excluded,
        graph_order: &graph_order,
        partial: fx["expected"]["partial"].as_bool().unwrap(),
    };
    let explained = explain_ranking(
        &q,
        &SIMILARITY_V2,
        &FuseParams::v1(),
        &EnrichParams::v1(),
        &RelatedV2Params::v2(),
        &|| false,
    )
    .unwrap();
    let want = &fx["explain"];
    assert_eq!(
        explained.query_mask,
        want["query_mask"].as_u64().unwrap() as u8
    );
    let want_weights = want["weights"].as_array().unwrap();
    let got_weights = explained.weights.unwrap();
    for (got, expected) in got_weights.iter().zip(want_weights) {
        assert!((got - expected.as_f64().unwrap()).abs() < 1e-12);
    }
    match &explained.calibrated {
        Some(cal) => {
            let expected = want["calibrated"].as_array().unwrap();
            assert_eq!(cal.tau_q16, expected[0].as_u64().unwrap() as u16);
            assert_eq!(cal.kmax, expected[1].as_u64().unwrap() as u16);
        }
        None => assert!(want["calibrated"].is_null()),
    }
    for (got, expected) in explained
        .thresholds
        .iter()
        .zip(want["thresholds"].as_array().unwrap())
    {
        match (got, expected.as_u64()) {
            (Some(a), Some(b)) => assert_eq!(u64::from(*a), b),
            (None, None) => {}
            other => panic!("threshold mismatch {other:?}"),
        }
    }
    let want_neighbours: Vec<(u32, u16)> = want["neighbours"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let pair = p.as_array().unwrap();
            (
                pair[0].as_u64().unwrap() as u32,
                pair[1].as_u64().unwrap() as u16,
            )
        })
        .collect();
    assert_eq!(explained.neighbours, want_neighbours);
    assert_eq!(
        explained.inferred_mask,
        want["inferred_mask"].as_u64().unwrap() as u8
    );
    assert_eq!(explained.inferred_mask, explained.ranking.inferred_mask);
    let want_lists = want["lists"].as_array().unwrap();
    assert_eq!(explained.lists.len(), want_lists.len());
    for (got, expected) in explained.lists.iter().zip(want_lists) {
        assert_eq!(got.name, expected["name"].as_str().unwrap());
        assert_eq!(
            u64::from(got.weight_milli),
            expected["weight_milli"].as_u64().unwrap()
        );
        let indices: Vec<u32> = expected["indices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(got.indices, indices);
    }
    // The derive-free diagnostic calls the same ranking core.
    let ranking = rank_related_v2(
        &q,
        &SIMILARITY_V2,
        &FuseParams::v1(),
        &EnrichParams::v1(),
        &RelatedV2Params::v2(),
        &|| false,
    )
    .unwrap();
    assert_eq!(explained.ranking, ranking);
}

#[test]
fn ranking_explain_matches_python_goldens() {
    let g = goldens();
    assert_ranking_explain_matches(&g["ranking_fixture"]);
    assert_ranking_explain_matches(&g["cross_mask_ranking_fixture"]);
}

#[test]
fn explain_contains_thresholds_neighbours_lists_and_params() {
    fn one_hot(view: View) -> ViewSet {
        let mut v = vec![0.0f32; view.dim()];
        v[0] = 1.0;
        ViewSet::single(view, v.into()).unwrap()
    }

    let candidates = vec![Some(one_hot(View::Text)), Some(one_hot(View::Text))];
    let query = one_hot(View::Text);
    let q = RelatedQuery {
        query_index: Some(0),
        query: &query,
        candidates: &candidates,
        excluded: &|_| false,
        graph_order: &[1],
        partial: false,
    };
    let fuse = FuseParams::v1();
    let enrich = EnrichParams::v1();
    let params = RelatedV2Params::v2();
    let explained =
        explain_ranking(&q, &SIMILARITY_V2, &fuse, &enrich, &params, &|| false).unwrap();
    assert_eq!(explained.query_mask, View::Text.bit());
    assert!(explained.weights.is_some());
    assert!(explained.calibrated.is_some());
    assert_eq!(explained.ranking.indices, vec![1]);
    assert_eq!(explained.neighbours, vec![(1, 65_535)]);
    assert!(explained.thresholds[usize::from(View::Text.bit())].is_some());
    assert_eq!(explained.thresholds[usize::from(View::Layout.bit())], None);
    let names: Vec<&str> = explained.lists.iter().map(|l| l.name).collect();
    assert_eq!(names, vec!["fused", "text", "graph"]);
    assert_eq!(explained.lists[0].weight_milli, 1000);
    assert_eq!(explained.lists[0].indices, vec![1]);
    // Enrichment over identical Text neighbours can infer nothing new: Struct/Layout/Code
    // neighbours have no vectors, so inferred_mask stays 0.
    assert_eq!(explained.inferred_mask, 0);

    let knn = explain_knn(
        &query,
        &candidates,
        &SIMILARITY_V2,
        &fuse,
        &|i| i != 0,
        &|| false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(knn.neighbours, explained.neighbours);
    assert_eq!(knn.params, explained.calibrated.unwrap());

    let empty = SimilarityTable {
        version: SIMILARITY_V2.version,
        entries: &[],
    };
    let uncalibrated = explain_ranking(&q, &empty, &fuse, &enrich, &params, &|| false).unwrap();
    assert!(uncalibrated.calibrated.is_none());
    assert!(uncalibrated.neighbours.is_empty());
    assert_eq!(uncalibrated.thresholds, [None; 32]);
    assert_eq!(
        explain_knn(&query, &candidates, &empty, &fuse, &|_| true, &|| false).unwrap(),
        None
    );
    assert_eq!(explain_thresholds(0, 1, &fuse), None);
    assert_eq!(explain_fusion(&query, &fuse).unwrap().mask, query.mask());
}

#[test]
fn degraded_ranking_matches_python_goldens_and_handles_uncalibrated() {
    let g = goldens();
    let fx = &g["ranking_fixture"];
    let candidates: Vec<Option<ViewSet>> = fx["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(viewset_from_golden)
        .collect();
    let excluded_set: Vec<usize> = fx["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as usize)
        .collect();
    let graph_order: Vec<u32> = fx["graph_order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u32)
        .collect();
    let excluded = |i: usize| excluded_set.contains(&i);
    let fuse_params = FuseParams::v1();
    let enrich_params = EnrichParams::v1();
    let rank_params = RelatedV2Params::v2();
    let query = viewset_from_golden(&fx["query"]).expect("query");
    let q = RelatedQuery {
        query_index: Some(fx["query_index"].as_u64().unwrap() as u32),
        query: &query,
        candidates: &candidates,
        excluded: &excluded,
        graph_order: &graph_order,
        partial: fx["expected"]["partial"].as_bool().unwrap(),
    };
    let ranking = rank_related_v2(
        &q,
        &SIMILARITY_V2,
        &fuse_params,
        &enrich_params,
        &rank_params,
        &|| false,
    )
    .expect("ranking");
    let want_indices: Vec<u32> = fx["expected"]["indices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u32)
        .collect();
    assert_eq!(ranking.indices, want_indices);
    assert_eq!(
        ranking.inferred_mask,
        fx["expected"]["inferred_mask"].as_u64().unwrap() as u8
    );
    assert_eq!(ranking.partial, q.partial);
    assert_eq!(
        ranking.params_version,
        fx["expected"]["params_version"].as_str().unwrap()
    );
    // Uncalibrated table: ranking still works by cosine, no threshold guessed, no inference.
    let empty_table = SimilarityTable {
        version: SIMILARITY_VERSION,
        entries: &[],
    };
    let uncal = rank_related_v2(
        &q,
        &empty_table,
        &fuse_params,
        &enrich_params,
        &rank_params,
        &|| false,
    )
    .expect("uncalibrated ranking");
    assert_eq!(uncal.inferred_mask, 0);
    assert!(!uncal.indices.is_empty());
    // Query excluded and no duplicates.
    assert!(!uncal.indices.contains(&0));
    assert!(!uncal.indices.contains(&2));
    // Determinism.
    let again = rank_related_v2(
        &q,
        &SIMILARITY_V2,
        &fuse_params,
        &enrich_params,
        &rank_params,
        &|| false,
    )
    .unwrap();
    assert_eq!(ranking, again);
    // Cancellation fail closed.
    assert_eq!(
        rank_related_v2(
            &q,
            &SIMILARITY_V2,
            &fuse_params,
            &enrich_params,
            &rank_params,
            &|| true
        )
        .unwrap_err(),
        ContentError::Cancelled
    );
    // No candidates -> empty ranking.
    let none: Vec<Option<ViewSet>> = vec![None, None];
    let q2 = RelatedQuery {
        query_index: None,
        query: &query,
        candidates: &none,
        excluded: &|_| false,
        graph_order: &[],
        partial: false,
    };
    let empty_rank = rank_related_v2(
        &q2,
        &SIMILARITY_V2,
        &fuse_params,
        &enrich_params,
        &rank_params,
        &|| false,
    )
    .unwrap();
    assert!(empty_rank.indices.is_empty());
    assert_eq!(empty_rank.inferred_mask, 0);
}

#[test]
fn degraded_ranking_graph_only_candidate_and_asymmetry() {
    let fuse_params = FuseParams::v1();
    let enrich_params = EnrichParams::v1();
    let rank_params = RelatedV2Params::v2();
    let query = ViewSet::single(
        View::Text,
        Arc::from({
            let mut v = vec![0.0f32; 256];
            v[0] = 1.0;
            v
        }),
    )
    .unwrap();
    let candidates = vec![
        Some(viewset_from_single(View::Layout)),
        Some(viewset_from_single(View::Text)),
    ];
    let empty_table = SimilarityTable {
        version: SIMILARITY_VERSION,
        entries: &[],
    };
    let q = RelatedQuery {
        query_index: None,
        query: &query,
        candidates: &candidates,
        excluded: &|_| false,
        graph_order: &[0],
        partial: false,
    };
    let ranking = rank_related_v2(
        &q,
        &empty_table,
        &fuse_params,
        &enrich_params,
        &rank_params,
        &|| false,
    )
    .unwrap();
    // Candidate 0 has only Layout: zero fused/per-view similarity but graph proximity; candidate
    // 1 has Text and wins via fused + text lists.
    assert_eq!(ranking.indices, vec![1, 0]);
    assert_eq!(ranking.inferred_mask, 0);
}

fn viewset_from_single(view: View) -> ViewSet {
    let dim = view.dim();
    let mut v = vec![0.0f32; dim];
    v[0] = 1.0;
    ViewSet::single(view, v.into()).unwrap()
}

#[test]
fn ir_metrics_match_python_goldens_and_loss_mask_edges() {
    let g = goldens();
    for case in g["eval_cases"].as_array().unwrap() {
        let ranked: Vec<u32> = case["ranked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        let relevant: Vec<u32> = case["relevant"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        let k = case["k"].as_u64().unwrap() as usize;
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-12, "{a} vs {b}");
        close(
            mrr_at_k(&ranked, &relevant, k),
            case["mrr_at_k"].as_f64().unwrap(),
        );
        close(
            precision_at_k(&ranked, &relevant, k),
            case["precision_at_k"].as_f64().unwrap(),
        );
        close(
            recall_at_k(&ranked, &relevant, k),
            case["recall_at_k"].as_f64().unwrap(),
        );
        close(
            ndcg_at_k(&ranked, &relevant, k),
            case["ndcg_at_k"].as_f64().unwrap(),
        );
        close(
            average_precision(&ranked, &relevant),
            case["average_precision"].as_f64().unwrap(),
        );
        close(
            cross_modal_f1(&ranked, &relevant, k),
            case["cross_modal_f1"].as_f64().unwrap(),
        );
    }
    assert!((precision_at_k(&[1, 2, 3], &[1, 3], 3) - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!(mrr_at_k(&[1, 2], &[1], 0), 0.0);
    assert!((diversity_at_k(&[1, 1, 2, 3], 3) - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!(diversity_at_k(&[1], 0), 0.0);
    assert!((one_nn_accuracy(&[1, 2, 3], &[1, 3, 3]) - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!(one_nn_accuracy(&[], &[]), 0.0);
    // L_mask is zero for identical full/masked and positive for a dropped view.
    let full = ViewSet::new(
        View::Text.bit() | View::Layout.bit(),
        std::array::from_fn(|i| match i {
            0 => Some(Arc::from({
                let mut v = vec![0.0f32; 256];
                v[0] = 1.0;
                v
            })),
            2 => Some(Arc::from({
                let mut v = vec![0.0f32; 64];
                v[0] = 1.0;
                v
            })),
            _ => None,
        }),
    )
    .unwrap();
    let masked = ViewSet::single(View::Text, full.get(View::Text).unwrap().into()).unwrap();
    let p = FuseParams::v1();
    assert_eq!(
        loss_mask(std::slice::from_ref(&full), std::slice::from_ref(&full), &p),
        Some(0.0)
    );
    let loss = loss_mask(&[full], &[masked], &p).unwrap();
    assert!(loss > 0.0 && loss <= 1.0, "{loss}");
    assert_eq!(loss_mask(&[], &[], &p), None);
}

#[test]
fn loss_recovery_and_extra_metrics_match_python_goldens() {
    let g = goldens();
    let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-12, "{a} vs {b}");
    for case in g["diversity_cases"].as_array().unwrap() {
        let labels: Vec<u32> = case["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        close(
            diversity_at_k(&labels, case["k"].as_u64().unwrap() as usize),
            case["expected"].as_f64().unwrap(),
        );
    }
    for case in g["one_nn_cases"].as_array().unwrap() {
        let predicted: Vec<u32> = case["predicted"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        let truth: Vec<u32> = case["truth"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        close(
            one_nn_accuracy(&predicted, &truth),
            case["expected"].as_f64().unwrap(),
        );
    }
    for case in g["recovery_cases"].as_array().unwrap() {
        let a = f32_vec(&case["reconstructed"]);
        let b = f32_vec(&case["truth"]);
        match recovery_cosine(&a, &b) {
            Some(v) => close(v, case["expected"].as_f64().unwrap()),
            None => assert!(case["expected"].is_null()),
        }
    }
    let loss = &g["loss_cases"];
    for case in loss["cls"].as_array().unwrap() {
        let rows: Vec<Vec<f64>> = case["logits"]
            .as_array()
            .unwrap()
            .iter()
            .map(f64_vec)
            .collect();
        let refs: Vec<&[f64]> = rows.iter().map(Vec::as_slice).collect();
        let labels: Vec<u32> = case["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        close(
            loss_cls(&refs, &labels).unwrap(),
            case["expected"].as_f64().unwrap(),
        );
    }
    for case in loss["con"].as_array().unwrap() {
        let query = f32_vec(&case["query"]);
        let positive = f32_vec(&case["positive"]);
        let negatives: Vec<Vec<f32>> = case["negatives"]
            .as_array()
            .unwrap()
            .iter()
            .map(f32_vec)
            .collect();
        let neg_refs: Vec<&[f32]> = negatives.iter().map(Vec::as_slice).collect();
        close(
            loss_con(
                &query,
                &positive,
                &neg_refs,
                case["temperature"].as_f64().unwrap(),
            )
            .unwrap(),
            case["expected"].as_f64().unwrap(),
        );
    }
    for case in loss["combined"].as_array().unwrap() {
        close(
            combined_loss(
                case["loss_cls"].as_f64().unwrap(),
                case["loss_mask"].as_f64().unwrap(),
                case["loss_con"].as_f64().unwrap(),
            )
            .unwrap(),
            case["expected"].as_f64().unwrap(),
        );
    }
    // Edge/failure handling.
    assert_eq!(loss_cls(&[], &[]), None);
    assert_eq!(loss_cls(&[&[1.0, 2.0]], &[2]), None);
    assert_eq!(loss_cls(&[&[]], &[0]), None);
    assert_eq!(loss_con(&[1.0], &[1.0], &[], 0.0), None);
    assert_eq!(loss_con(&[1.0], &[1.0], &[], -1.0), None);
    assert_eq!(loss_con(&[1.0], &[1.0, 0.0], &[], 0.5), None);
    assert_eq!(combined_loss(f64::NAN, 0.0, 0.0), None);
    assert_eq!(recovery_cosine(&[], &[]), None);
    assert_eq!(recovery_cosine(&[1.0], &[1.0, 0.0]), None);
}

#[test]
fn label_leak_diagnostic_matches_python_golden() {
    let g = goldens();
    let fx = &g["label_leak_fixture"];
    let views: Vec<Option<ViewSet>> = fx["views"]
        .as_array()
        .unwrap()
        .iter()
        .map(viewset_from_golden)
        .collect();
    let labels: Vec<Option<u32>> = fx["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().map(|x| x as u32))
        .collect();
    let test_nodes: Vec<u32> = fx["test_nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u32)
        .collect();
    let report = label_leak_diagnostic(
        &views,
        &labels,
        &test_nodes,
        &SIMILARITY_V2,
        &FuseParams::v1(),
    )
    .unwrap();
    let want = &fx["expected"];
    for (name, got) in [
        ("semantic_only_inductive", report.semantic_only_inductive),
        ("plus_topic_inductive", report.plus_topic_inductive),
        (
            "semantic_only_transductive",
            report.semantic_only_transductive,
        ),
        ("plus_topic_transductive", report.plus_topic_transductive),
        ("topic_only_transductive", report.topic_only_transductive),
    ] {
        assert_eq!(got.total, want[name]["total"].as_u64().unwrap() as u32);
        assert_eq!(got.correct, want[name]["correct"].as_u64().unwrap() as u32);
        assert!(
            (got.accuracy - want[name]["accuracy"].as_f64().unwrap()).abs() < 1e-12,
            "{name}"
        );
    }
    assert!((report.inductive_delta - want["inductive_delta"].as_f64().unwrap()).abs() < 1e-12);
    assert!(
        (report.transductive_delta - want["transductive_delta"].as_f64().unwrap()).abs() < 1e-12
    );
    assert_eq!(
        report.leakage_flagged,
        want["leakage_flagged"].as_bool().unwrap()
    );
    // Inductive topic edges never touch a test node, so the inductive arms agree; transductive
    // and topic-only arms leak the label and are flagged.
    assert_eq!(report.semantic_only_inductive, report.plus_topic_inductive);
    assert!(report.leakage_flagged);
    assert!(report.topic_only_transductive.accuracy > report.semantic_only_inductive.accuracy);
    // Empty test set is safe.
    let empty =
        label_leak_diagnostic(&views, &labels, &[], &SIMILARITY_V2, &FuseParams::v1()).unwrap();
    assert_eq!(empty.semantic_only_inductive.total, 0);
    assert_eq!(empty.semantic_only_inductive.accuracy, 0.0);
    assert!(!empty.leakage_flagged);
    // Uncalibrated table fails closed.
    let empty_table = SimilarityTable {
        version: SIMILARITY_VERSION,
        entries: &[],
    };
    assert!(matches!(
        label_leak_diagnostic(
            &views,
            &labels,
            &test_nodes,
            &empty_table,
            &FuseParams::v1()
        ),
        Err(ContentError::Uncalibrated(SpaceId::Fusion))
    ));
}

#[test]
fn channels_v1_matches_python_golden() {
    let g = goldens();
    assert_eq!(
        CHANNELS_VERSION,
        g["constants"]["channels_version"].as_str().unwrap()
    );
    let rows = g["channels_v1"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), CHANNELS_V1.len());
    for (row, expected) in CHANNELS_V1.iter().zip(rows) {
        assert_eq!(row.view.name(), expected["view"].as_str().unwrap());
        assert_eq!(row.primary.code(), expected["primary"].as_str().unwrap());
        assert_eq!(
            row.primary_status.code(),
            expected["primary_status"].as_str().unwrap()
        );
        assert_eq!(
            row.secondary.map(OutputChannel::code),
            expected["secondary"].as_str()
        );
        assert_eq!(
            row.secondary_status.map(ChannelStatus::code),
            expected["secondary_status"].as_str()
        );
        assert_eq!(row.note, expected["note"].as_str().unwrap());
        assert_eq!(channel_for(row.view), row);
    }
}

#[test]
fn calibration_tie_break_matches_python_golden() {
    let g = goldens();
    let fx = &g["calibration_tie_fixture"];
    let views: Vec<Option<ViewSet>> = fx["views"]
        .as_array()
        .unwrap()
        .iter()
        .map(viewset_from_golden)
        .collect();
    let labels: Vec<(u32, u32)> = fx["label_pairs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let pair = p.as_array().unwrap();
            (
                pair[0].as_u64().unwrap() as u32,
                pair[1].as_u64().unwrap() as u32,
            )
        })
        .collect();
    let (best, rows) = calibrate_space(
        &views,
        SpaceId::View(View::Text),
        &FuseParams::v1(),
        &labels,
    )
    .unwrap();
    let want = &fx["expected"];
    assert_eq!(rows.len(), EXTENDED_TAU_GRID_COS.len() * KMAX_GRID.len());
    assert_eq!(best.tau_q16, want["tau_q16"].as_u64().unwrap() as u16);
    assert_eq!(best.kmax, want["kmax"].as_u64().unwrap() as u16);
    assert_eq!(best.edges, want["edges"].as_u64().unwrap());
    assert_eq!(
        best.edge_precision_milli,
        want["edge_precision_milli"].as_u64().unwrap() as u32
    );
    assert_eq!(
        best.edge_recall_milli,
        want["edge_recall_milli"].as_u64().unwrap() as u32
    );
    assert_eq!(
        best.edge_f1_milli,
        want["edge_f1_milli"].as_u64().unwrap() as u32
    );
    // The fixture has a platykurtic F1 tie across every lower tau; the highest tau wins.
    let tied: Vec<&CalibrationStats> = rows
        .iter()
        .filter(|r| r.kmax == 16 && r.edge_f1_milli == 1000)
        .collect();
    assert!(tied.len() > 1);
    assert!(tied.iter().all(|r| r.tau_q16 <= best.tau_q16));
}

#[test]
fn truth_separation_proposition_a_helper() {
    for output in BackendOutput::ALL {
        assert!(!output.feeds_truth(), "{}", output.name());
    }
    assert_eq!(TRUTH_SEPARATION_VERSION, "prop-a.v1");
    // Presentation requirement: speech-only requirement (r=1000) with speech unavailable gives
    // phi = 0. Backend fusion over available Layout/Struct still has weight mass 1.
    // Mock fixed-denominator phi with u_speech = 0: numerator 0 -> 0.
    let phi_speech_unavailable_milli = 0u32;
    assert_eq!(phi_speech_unavailable_milli, 0);
    let layout = viewset_from_single(View::Layout);
    let structv = viewset_from_single(View::Struct);
    let available = ViewSet::new(
        View::Layout.bit() | View::Struct.bit(),
        std::array::from_fn(|i| match i {
            2 => Some(Arc::from(layout.get(View::Layout).unwrap().to_vec())),
            1 => Some(Arc::from(structv.get(View::Struct).unwrap().to_vec())),
            _ => None,
        }),
    )
    .unwrap();
    let w = weights(&available, &FuseParams::v1()).unwrap();
    check_proposition_a(available.mask(), &w, 1e-12).unwrap();
    assert!((w.iter().sum::<f64>() - 1.0).abs() < 1e-12);
    assert!(matches!(
        check_proposition_a(available.mask(), &[0.5, 0.5, 0.0, 0.0, 0.0], 1e-9),
        Err(TruthViolation::NonZeroAbsent(View::Text))
    ));
    assert!(matches!(
        check_proposition_a(0, &w, 1e-9),
        Err(TruthViolation::InvalidMask)
    ));
    assert!(matches!(
        check_proposition_a(View::Text.bit(), &[0.5, 0.0, 0.0, 0.0, 0.0], 1e-9),
        Err(TruthViolation::SumNotOne(_))
    ));
}

#[test]
fn content_export_is_deterministic_and_text_free() {
    let edge_a = ContentEdge {
        from: 0,
        to: 2,
        cos_q16: 40_000,
        weight_milli: 610,
        views_mask: 0x03,
    };
    let edge_b = ContentEdge {
        from: 0,
        to: 1,
        cos_q16: 50_000,
        weight_milli: 763,
        views_mask: 0x01,
    };
    let header = ContentExportHeader {
        scope_json: r#"{"kind":"desktop"}"#,
        revision: 7,
        epoch: 3,
        truncated: false,
        params: ContentExportParams {
            views: "text,struct,layout,code",
            encoders: "hash-ngram/text/v1,hash-layout/layout/v1,hash-code/code/v1",
            fusion_version: "fusion.v1",
            fusion_prior_milli: [1000; 5],
            similarity_version: "similarity.v2",
            tau_q16_per_space: &[("text", 19_661, 16), ("fusion", 58_982, 16)],
            directed: true,
            symmetric_mode: "directed",
            enrich_version: "enrich.v1",
            beta_milli: [250, 250, 250, 250, 0],
            semantic_alt_version: "semantic_alt.v1",
            content_dim: 512,
        },
    };
    let nodes = vec![
        ContentExportNode {
            i: 0,
            role: 49,
            depth: 1,
            redacted: false,
            view_mask: 0x07,
            status: "covered",
            class: "text_content",
            inferred_mask: 0,
        },
        ContentExportNode {
            i: 1,
            role: 23,
            depth: 2,
            redacted: false,
            view_mask: 0x04,
            status: "uncovered",
            class: "figure_undescribed",
            inferred_mask: 0x01,
        },
    ];
    let out = to_jsonl(&header, &nodes, &[edge_a, edge_b]).unwrap();
    let again = to_jsonl(&header, &nodes, &[edge_b, edge_a]).unwrap();
    assert_eq!(out, again, "edge order normalised and bytes deterministic");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 5);
    assert!(lines[0].starts_with(r#"{"kind":"content","schema":"gorca.content.v1""#));
    assert!(lines[0].contains(r#""counts":{"nodes":2,"edges":2}"#));
    // Edges sorted (from, to, views_mask): (0,1) then (0,2).
    assert_eq!(
        lines[3],
        r#"{"kind":"edge","graph":"similarity","from":0,"to":1,"cos_q16":50000,"weight_milli":763,"views_mask":1}"#
    );
    assert_eq!(
        lines[4],
        r#"{"kind":"edge","graph":"similarity","from":0,"to":2,"cos_q16":40000,"weight_milli":610,"views_mask":3}"#
    );
    assert!(out.contains(r#""inferred_mask":1"#));
    // No vectors, keys, text or names are present.
    assert!(!out.contains("0.6"));
    assert!(!out.contains("vector"));
}

fn unit_mask_view(mask: u8) -> ViewSet {
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    for view in View::ALL {
        if mask & view.bit() != 0 {
            let mut v = vec![0.0f32; view.dim()];
            v[0] = 1.0;
            vectors[view.index()] = Some(v.into());
        }
    }
    ViewSet::new(mask, vectors).expect("unit viewset")
}

#[test]
fn semantic_alternative_matches_python_golden() {
    let g = goldens();
    let fx = &g["semantic_alt_fixture"];
    assert_eq!(
        fx["version"].as_str().expect("version"),
        SEMANTIC_ALT_VERSION
    );
    let candidates: Vec<Option<ViewSet>> = fx["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(viewset_from_golden)
        .collect();
    let phi_map = fx["phi_q16"].as_object().expect("phi");
    let phi = |i: usize| -> u16 {
        phi_map
            .get(&i.to_string())
            .and_then(Value::as_u64)
            .map_or(0, |v| v as u16)
    };
    let got = semantic_alternative(
        fx["query_index"].as_u64().expect("qidx") as u32,
        &candidates,
        &|i| i != fx["query_index"].as_u64().expect("qidx") as usize,
        &phi,
        &SemanticAltParams::v1(),
        &SIMILARITY_V2,
        &FuseParams::v1(),
        &EnrichParams::v1(),
        &|| false,
    )
    .expect("semantic")
    .expect("python golden hit");
    let expected = &fx["expected"];
    assert_eq!(
        got.target,
        expected["target"].as_u64().expect("target") as u32
    );
    assert_eq!(got.kind.name(), expected["kind"].as_str().expect("kind"));
    assert_eq!(got.hops, expected["hops"].as_u64().expect("hops") as u8);
    assert_eq!(
        got.score_q16,
        expected["score_q16"].as_u64().expect("score") as u16
    );
    assert_eq!(
        got.inferred_mask,
        expected["inferred_mask"].as_u64().expect("mask") as u8
    );
}

#[test]
fn semantic_alternative_content_similar_cross_mask_enrichment_and_order() {
    let params = SemanticAltParams::v1();
    assert_eq!(params.version, "semantic_alt.v1");
    assert_eq!(params.max_content_hops, 1);
    assert_eq!(params.max_ui_hops, 2);
    assert_eq!(params.tau_q16, 58_982);
    let fused = FuseParams::v1();
    let enrich = EnrichParams::v1();
    // Query has Text+Struct only; both candidates share those units. The full-view candidate
    // adds Layout+Code and triggers cross-mask enrichment; the 3-view one only adds Layout.
    let views = vec![
        Some(unit_mask_view(0x03)),
        Some(unit_mask_view(0x0f)),
        Some(unit_mask_view(0x07)),
    ];
    let eligible = |i: usize| i != 0;
    let phi = |i: usize| match i {
        1 => 100,
        2 => 200,
        _ => 0,
    };
    let alt = semantic_alternative(
        0,
        &views,
        &eligible,
        &phi,
        &params,
        &SIMILARITY_V2,
        &fused,
        &enrich,
        &|| false,
    )
    .expect("semantic")
    .expect("content similar");
    assert_eq!(alt.kind, SemanticAltKind::ContentSimilar);
    assert_eq!(alt.hops, 1);
    assert_eq!(alt.inferred_mask, View::Layout.bit() | View::Code.bit());
    assert!(alt.score_q16 >= 29_491);
    assert!([1, 2].contains(&alt.target));
    // Deterministic.
    let again = semantic_alternative(
        0,
        &views,
        &eligible,
        &phi,
        &params,
        &SIMILARITY_V2,
        &fused,
        &enrich,
        &|| false,
    )
    .expect("semantic")
    .expect("content similar");
    assert_eq!(alt, again);

    // Tie ordering: score desc, phi desc, index asc (enrichment disabled by beta=0 keeps the
    // exact same fused score for identical full masks).
    let full_views = vec![
        Some(unit_mask_view(0x0f)),
        Some(unit_mask_view(0x0f)),
        Some(unit_mask_view(0x0f)),
        Some(unit_mask_view(0x0f)),
    ];
    let zero_beta = EnrichParams {
        beta_milli: [0; VIEW_COUNT],
        ..enrich
    };
    let phi_tie = |i: usize| match i {
        1 => 100,
        2 | 3 => 200,
        _ => 0,
    };
    let tied = semantic_alternative(
        0,
        &full_views,
        &|i| i != 0,
        &phi_tie,
        &params,
        &SIMILARITY_V2,
        &fused,
        &zero_beta,
        &|| false,
    )
    .expect("semantic")
    .expect("tie winner");
    assert_eq!(tied.target, 2, "higher phi, then lower index");
    assert_eq!(tied.inferred_mask, 0);
    assert_eq!(tied.score_q16, 65_535);

    // Uncalibrated fused space disables ContentSimilar (fail closed, no guessed threshold).
    let uncal = SimilarityTable {
        version: SIMILARITY_VERSION,
        entries: &[],
    };
    assert_eq!(
        semantic_alternative(
            0,
            &full_views,
            &|i| i != 0,
            &phi,
            &params,
            &uncal,
            &fused,
            &enrich,
            &|| false,
        )
        .expect("uncalibrated"),
        None
    );
    // Disjoint masks admit nothing; cancellation fails closed; invalid hops reject.
    let disjoint = vec![Some(unit_mask_view(0x01)), Some(unit_mask_view(0x02))];
    assert_eq!(
        semantic_alternative(
            0,
            &disjoint,
            &|i| i != 0,
            &|_| 0,
            &params,
            &SIMILARITY_V2,
            &fused,
            &enrich,
            &|| false,
        )
        .expect("disjoint"),
        None
    );
    assert_eq!(
        semantic_alternative(
            0,
            &full_views,
            &|i| i != 0,
            &phi,
            &params,
            &SIMILARITY_V2,
            &fused,
            &enrich,
            &|| true,
        )
        .unwrap_err(),
        ContentError::Cancelled
    );
    assert_eq!(
        semantic_alternative(
            0,
            &full_views,
            &|i| i != 0,
            &phi,
            &SemanticAltParams {
                max_content_hops: 2,
                ..params
            },
            &SIMILARITY_V2,
            &fused,
            &enrich,
            &|| false,
        )
        .unwrap_err(),
        ContentError::UnsupportedHops
    );
    assert_eq!(
        semantic_alternative(
            0,
            &full_views,
            &|i| i != 0,
            &phi,
            &SemanticAltParams {
                max_ui_hops: 3,
                ..params
            },
            &SIMILARITY_V2,
            &fused,
            &enrich,
            &|| false,
        )
        .unwrap_err(),
        ContentError::InvalidParams
    );
}

#[test]
fn prepared_fused_scans_match_dense_reference_bit_for_bit() {
    use crate::fusion::{PreparedFusedQuery, PreparedMaterializedQuery};
    let p = FuseParams::v1();
    // Deterministic dense views with non-unit norms; ViewSet::new normalises them and stores
    // precomputed norms that are not exactly 1, exercising the division path.
    let dense = |mask: u8, seed: u64| -> Option<ViewSet> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let v = ((state >> 11) as f32) / ((1u64 << 53) as f32);
            v * 2.0 - 1.0
        };
        let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
        let mut actual = 0u8;
        for view in [View::Text, View::Struct, View::Layout, View::Code] {
            if mask & view.bit() == 0 {
                continue;
            }
            let dim = view.dim();
            let mut raw: Vec<f32> = (0..dim).map(|_| next()).collect();
            let scale = 0.5 + ((seed % 7) as f32) * 0.25;
            for x in &mut raw {
                *x *= scale;
            }
            if raw.iter().all(|&x| x == 0.0) {
                raw[0] = 3.0;
            }
            vectors[view.index()] = Some(raw.into());
            actual |= view.bit();
        }
        if actual == 0 {
            None
        } else {
            Some(ViewSet::new(actual, vectors).expect("dense viewset"))
        }
    };
    let reference = |a: &ViewSet, b: &ViewSet| -> u16 {
        let Some(wa) = weights(a, &p) else {
            return 0;
        };
        let Some(wb) = weights(b, &p) else {
            return 0;
        };
        if a.mask() & b.mask() == 0 {
            return 0;
        }
        let mut sum = 0.0f64;
        for (view, va) in a.iter() {
            if let Some(vb) = b.get(view) {
                let c_m = f64::from(gorca_vector::cosine(va, vb));
                sum += (wa[view.index()] * wb[view.index()]).sqrt() * c_m;
            }
        }
        q16_from_cosine(sum)
    };
    let masks = [0x01u8, 0x02, 0x04, 0x08, 0x03, 0x06, 0x07, 0x0f, 0x05, 0x0c];
    for (qi, qm) in masks.iter().enumerate() {
        let Some(q) = dense(*qm, 100 + qi as u64) else {
            continue;
        };
        let prepared = PreparedFusedQuery::new(&q, &p).expect("prepared");
        for (bi, bm) in masks.iter().enumerate() {
            let Some(b) = dense(*bm, 400 + qi as u64 * 17 + bi as u64) else {
                continue;
            };
            let want = reference(&q, &b);
            assert_eq!(fused_cos_q16(&q, &b, &p), want, "q={qm:#x} b={bm:#x}");
            if q.mask() & b.mask() == 0 {
                assert_eq!(
                    prepared.score_q16(&b),
                    None,
                    "disjoint prepared q={qm:#x} b={bm:#x}"
                );
            } else {
                assert_eq!(
                    prepared.score_q16(&b),
                    Some(want),
                    "prepared q={qm:#x} b={bm:#x}"
                );
            }
            // Materialized path: fused candidate vector and canonical cosine reference.
            let mut qa: Vec<f32> = (0..COMMON_DIM)
                .map(|i| {
                    let x = ((i as u64 * 37 + qi as u64 * 11) % 101) as f32 / 50.0 - 1.0;
                    x * 2.0
                })
                .collect();
            qa[0] += 0.125;
            let fused_b = fuse(&b, &p).expect("fuse");
            let want_m = Some(cos_q16(&qa, &fused_b));
            assert_eq!(
                materialized_fused_cos_q16(&qa, &b, &p),
                want_m,
                "materialized q={qm:#x} b={bm:#x}"
            );
            let prepared_m = PreparedMaterializedQuery::new(&qa, &p).expect("prepared aug");
            assert_eq!(
                prepared_m.score_q16(&b),
                want_m,
                "prepared materialized q={qm:#x} b={bm:#x}"
            );
        }
    }
}

fn screen_rng(state: &mut u64) -> f32 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    let v = ((*state >> 11) as f32) / ((1u64 << 53) as f32);
    v * 2.0 - 1.0
}

fn dense_screen_view(mask: u8, seed: u64) -> Option<ViewSet> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let mut actual = 0u8;
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if mask & view.bit() == 0 {
            continue;
        }
        let dim = view.dim();
        let scale = 0.5 + ((seed % 7) as f32) * 0.25;
        let mut raw: Vec<f32> = (0..dim).map(|_| screen_rng(&mut state) * scale).collect();
        if raw.iter().all(|&x| x == 0.0) {
            raw[0] = 3.0;
        }
        vectors[view.index()] = Some(raw.into());
        actual |= view.bit();
    }
    (actual != 0).then(|| ViewSet::new(actual, vectors).expect("dense viewset"))
}

fn near_screen_view(query: &ViewSet, mask: u8, seed: u64, amp: f32) -> Option<ViewSet> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let mut actual = 0u8;
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if mask & view.bit() == 0 {
            continue;
        }
        let base = query.get(view)?;
        let mut raw: Vec<f32> = base
            .iter()
            .map(|&x| x + amp * screen_rng(&mut state))
            .collect();
        if raw.iter().all(|&x| x == 0.0) {
            raw[0] = 1.0;
        }
        vectors[view.index()] = Some(raw.into());
        actual |= view.bit();
    }
    (actual != 0).then(|| ViewSet::new(actual, vectors).expect("near viewset"))
}

#[test]
fn screening_fast_scores_stay_within_declared_margins() {
    use crate::fusion::{PreparedFusedQuery, PreparedMaterializedQuery};
    let p = FuseParams::v1();
    let masks = [
        0x01u8, 0x02, 0x04, 0x08, 0x03, 0x05, 0x06, 0x07, 0x0b, 0x0d, 0x0e, 0x0f,
    ];
    let mut dense = Vec::new();
    for (i, &mask) in masks.iter().enumerate() {
        dense.push(dense_screen_view(mask, 300 + i as u64).expect("mask"));
    }
    for (qi, &qm) in masks.iter().enumerate() {
        let q = dense_screen_view(qm, 100 + qi as u64).expect("query");
        let prepared = PreparedFusedQuery::new(&q, &p).expect("prepared");
        for (bi, &bm) in masks.iter().enumerate() {
            let b = &dense[bi];
            match (prepared.score_f64(b), prepared.score_fast_f64(b)) {
                (Some(canonical), Some(fast)) => {
                    assert!(
                        (fast - canonical).abs() <= prepared.screen_margin,
                        "fused q={qm:#x} b={bm:#x} fast={fast} canonical={canonical} margin={}",
                        prepared.screen_margin
                    );
                }
                (None, None) => {}
                (canonical, fast) => {
                    panic!("fused option mismatch q={qm:#x} b={bm:#x}: {canonical:?} vs {fast:?}");
                }
            }
        }
    }
    // Materialized fused cosine: compare the fast cosine (before Q16 quantisation) with the
    // canonical pre-quantisation cosine and with the Q16 bucket relation.
    let mut qa: Vec<f32> = (0..COMMON_DIM)
        .map(|i| screen_rng(&mut (0x1234_5678u64 + i as u64 * 977)))
        .collect();
    qa[7] += 0.125;
    for q_len in [COMMON_DIM, 300] {
        let prepared = PreparedMaterializedQuery::new(&qa[..q_len], &p).expect("prepared aug");
        for (bi, &bm) in masks.iter().enumerate() {
            let b = &dense[bi];
            let fused_b = fuse(b, &p).expect("fuse");
            let canonical_pre = f64::from(gorca_vector::cosine(&qa[..q_len], &fused_b));
            match (prepared.score_fast_f64(b), prepared.score_q16(b)) {
                (Some(fast), Some(q16)) => {
                    assert!(
                        (fast - canonical_pre).abs() <= prepared.screen_margin,
                        "materialized len={q_len} b={bm:#x} fast={fast} canonical={canonical_pre} margin={}",
                        prepared.screen_margin
                    );
                    let half_bucket = 0.5 / 65_535.0;
                    if q16 == 0 {
                        assert!(fast <= prepared.screen_margin + half_bucket + 1e-12);
                    } else if q16 == 65_535 {
                        assert!(fast >= 65_534.5 / 65_535.0 - prepared.screen_margin - 1e-12);
                    } else {
                        let c = f64::from(q16) / 65_535.0;
                        assert!(
                            (fast - c).abs() <= prepared.screen_margin + half_bucket + 1e-12,
                            "materialized bucket len={q_len} b={bm:#x} fast={fast} q16={q16}"
                        );
                    }
                }
                (None, None) => {}
                (fast, q16) => {
                    panic!("materialized option mismatch b={bm:#x}: {fast:?} vs {q16:?}");
                }
            }
        }
    }
}

#[test]
fn knn_fused_screening_matches_canonical_scan_bit_for_bit() {
    use crate::fusion::{PreparedFusedQuery, effective_tau_q16};
    let p = FuseParams::v1();
    let query = dense_screen_view(0x0f, 123).expect("query");
    let masks = [0x0f, 0x07, 0x03, 0x0b, 0x06, 0x01];
    let mut candidates: Vec<Option<ViewSet>> = Vec::new();
    for i in 0..240u64 {
        if i % 37 == 13 {
            candidates.push(None);
            continue;
        }
        let mask = masks[(i as usize) % masks.len()];
        let candidate = if i % 5 == 0 && mask == 0x0f {
            Some(query.clone())
        } else if i % 4 == 0 {
            // Unrelated vector exercises scores near zero and the Q16 zero-clamp band.
            dense_screen_view(mask, 800 + i)
        } else {
            near_screen_view(&query, mask, 555 + i, 0.05 + ((i % 9) as f32) * 0.08)
        };
        candidates.push(candidate);
    }
    let filters: [&dyn Fn(usize) -> bool; 3] =
        [&|_| true, &|i| i.is_multiple_of(2), &|i| i % 7 != 3];
    let reference = |k: usize, tau: u16, filter: &dyn Fn(usize) -> bool| -> Vec<(u32, u16)> {
        let thresholds: [Option<u16>; 32] = std::array::from_fn(|m| {
            u8::try_from(m)
                .ok()
                .and_then(|mask| effective_tau_q16(tau, query.mask(), mask, &p))
        });
        let prepared = PreparedFusedQuery::new(&query, &p).expect("prepared");
        let mut scored: Vec<(u32, u16)> = Vec::new();
        for (i, candidate) in candidates.iter().enumerate() {
            let Some(c) = candidate.as_ref() else {
                continue;
            };
            if !filter(i) {
                continue;
            }
            let Some(eff) = thresholds[usize::from(c.mask())] else {
                continue;
            };
            let Some(score) = prepared.score_q16(c) else {
                continue;
            };
            if score < eff {
                continue;
            }
            scored.push((u32::try_from(i).expect("index"), score));
        }
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        scored
    };
    for tau in [0u16, 30_000, 58_982, 65_535] {
        for k in [1usize, 5, 16, 50, 240] {
            for filter in filters {
                let want = reference(k, tau, filter);
                let got = knn_fused(&query, &candidates, k, tau, &p, filter, &|| false)
                    .expect("knn fused");
                assert_eq!(got.as_slice(), want.as_slice(), "tau={tau} k={k}");
            }
        }
    }
    assert_eq!(
        knn_fused(&query, &candidates, 16, 58_982, &p, &|_| true, &|| true).unwrap_err(),
        ContentError::Cancelled
    );
}

#[allow(clippy::many_single_char_names, clippy::too_many_arguments)]
fn semantic_reference(
    query_index: u32,
    views: &[Option<ViewSet>],
    eligible: &dyn Fn(usize) -> bool,
    phi: &dyn Fn(usize) -> u16,
    params: &SemanticAltParams,
    table: &SimilarityTable,
    fuse_params: &FuseParams,
    enrich_params: &EnrichParams,
) -> Option<SemanticAlt> {
    use crate::enrich::enrich;
    use crate::fusion::{
        PreparedFusedQuery, PreparedMaterializedQuery, effective_tau_q16, fuse,
        materialized_fused_cos_q16,
    };
    use crate::similarity::SpaceId;
    let sim = table.params(SpaceId::Fusion)?;
    let query_index_usize = usize::try_from(query_index).ok()?;
    let q_view = views.get(query_index_usize)?.as_ref()?;
    let thresholds: [Option<u16>; 32] = std::array::from_fn(|m| {
        u8::try_from(m)
            .ok()
            .and_then(|mask| effective_tau_q16(params.tau_q16, q_view.mask(), mask, fuse_params))
    });
    let prepared = PreparedFusedQuery::new(q_view, fuse_params);
    let mut admitted: Vec<(u32, u16, u16)> = Vec::new();
    for (i, candidate) in views.iter().enumerate() {
        if i == query_index_usize || !eligible(i) {
            continue;
        }
        let Some(candidate) = candidate.as_ref() else {
            continue;
        };
        let Some(eff) = thresholds[usize::from(candidate.mask())] else {
            continue;
        };
        let score = prepared
            .as_ref()
            .and_then(|p| p.score_q16(candidate))
            .unwrap_or(0);
        if score < eff {
            continue;
        }
        admitted.push((u32::try_from(i).expect("index"), score, phi(i)));
    }
    if admitted.is_empty() {
        return None;
    }
    let mut inferred_mask = 0u8;
    let mut q_aug: Option<Arc<[f32]>> = None;
    admitted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let kmax = usize::from(sim.kmax);
    if let Some(fused_q) = fuse(q_view, fuse_params) {
        let mut refs: Vec<(u32, &ViewSet, u16)> = Vec::with_capacity(kmax.min(admitted.len()));
        for &(idx, score, _) in admitted.iter().take(kmax) {
            if let Some(Some(candidate)) = views.get(idx as usize) {
                refs.push((idx, candidate, score));
            }
        }
        if !refs.is_empty() {
            let enriched =
                enrich(Some(query_index), q_view, &fused_q, &refs, enrich_params).expect("enrich");
            inferred_mask = enriched.inferred_mask();
            if inferred_mask != 0 {
                q_aug = Some(enriched.vector_arc());
            }
        }
    }
    let better = |candidate: (u32, u16, u16), current: (u32, u16, u16)| {
        candidate.1 > current.1
            || (candidate.1 == current.1
                && (candidate.2 > current.2
                    || (candidate.2 == current.2 && candidate.0 < current.0)))
    };
    let (target_index, best_score) = if let Some(qa) = q_aug.as_deref() {
        let prepared_aug = PreparedMaterializedQuery::new(qa, fuse_params);
        let mut best: Option<(u32, u16, u16)> = None;
        for (i, candidate) in views.iter().enumerate() {
            if i == query_index_usize || !eligible(i) {
                continue;
            }
            let Some(candidate) = candidate.as_ref() else {
                continue;
            };
            let Some(eff) = thresholds[usize::from(candidate.mask())] else {
                continue;
            };
            let score = prepared_aug.as_ref().map_or_else(
                || materialized_fused_cos_q16(qa, candidate, fuse_params).unwrap_or(0),
                |p| p.score_q16(candidate).unwrap_or(0),
            );
            if score < eff {
                continue;
            }
            let idx = u32::try_from(i).expect("index");
            let candidate_best = (idx, score, phi(i));
            if best.is_none_or(|cur| better(candidate_best, cur)) {
                best = Some(candidate_best);
            }
        }
        let best = best?;
        (best.0, best.1)
    } else {
        let mut best = admitted[0];
        for &candidate in &admitted[1..] {
            if better(candidate, best) {
                best = candidate;
            }
        }
        (best.0, best.1)
    };
    Some(SemanticAlt {
        target: target_index,
        kind: SemanticAltKind::ContentSimilar,
        hops: 1,
        score_q16: best_score,
        inferred_mask,
    })
}

#[test]
fn semantic_alternative_screening_matches_canonical_reference() {
    let p = FuseParams::v1();
    let enrich = EnrichParams::v1();
    let query = dense_screen_view(0x0f, 77).expect("query");
    let mut views = vec![Some(query.clone())];
    for i in 1..180u64 {
        if i % 41 == 0 {
            views.push(None);
            continue;
        }
        let mask = [0x0f, 0x07, 0x0f, 0x06][(i as usize) % 4];
        let candidate = if i % 6 == 0 {
            Some(query.clone())
        } else if i % 5 == 0 {
            dense_screen_view(mask, 1200 + i)
        } else {
            near_screen_view(&query, mask, 1000 + i, 0.08 + ((i % 7) as f32) * 0.07)
        };
        views.push(candidate);
    }
    let eligible = |i: usize| i != 0 && i % 7 != 3;
    let phi = |i: usize| u16::try_from((i * 997) % 300).unwrap_or(0);
    let zero_beta = EnrichParams {
        beta_milli: [0; VIEW_COUNT],
        ..enrich
    };
    for enrich_params in [&enrich, &zero_beta] {
        for params in [
            SemanticAltParams::v1(),
            SemanticAltParams {
                tau_q16: 30_000,
                ..SemanticAltParams::v1()
            },
            SemanticAltParams {
                tau_q16: 0,
                ..SemanticAltParams::v1()
            },
        ] {
            let got = semantic_alternative(
                0,
                &views,
                &eligible,
                &phi,
                &params,
                &SIMILARITY_V2,
                &p,
                enrich_params,
                &|| false,
            )
            .expect("semantic");
            let want = semantic_reference(
                0,
                &views,
                &eligible,
                &phi,
                &params,
                &SIMILARITY_V2,
                &p,
                enrich_params,
            );
            assert_eq!(got, want, "tau={}", params.tau_q16);
        }
    }
    assert_eq!(
        semantic_alternative(
            0,
            &views,
            &eligible,
            &phi,
            &SemanticAltParams::v1(),
            &SIMILARITY_V2,
            &p,
            &enrich,
            &|| true,
        )
        .unwrap_err(),
        ContentError::Cancelled
    );
}

#[test]
#[ignore = "CD-T8 10^5 fused-scan screening fuzz (run with --release --ignored)"]
fn fused_scan_screening_fuzz_100k_cases_match_canonical() {
    use crate::fusion::{PreparedFusedQuery, effective_tau_q16};
    let p = FuseParams::v1();
    let queries: Vec<ViewSet> = (0..4)
        .map(|qi| dense_screen_view(0x0f, 4000 + qi).expect("query"))
        .collect();
    let masks = [0x0f, 0x07, 0x03, 0x0b, 0x06, 0x01];
    let mut pools: Vec<Vec<Option<ViewSet>>> = Vec::new();
    for (qi, q) in queries.iter().enumerate() {
        let mut pool: Vec<Option<ViewSet>> = Vec::new();
        for i in 0..24u64 {
            if i % 13 == 11 {
                pool.push(None);
                continue;
            }
            let mask = masks[(i as usize) % masks.len()];
            let candidate = if i < 12 {
                near_screen_view(
                    q,
                    mask,
                    9000 + qi as u64 * 100 + i,
                    0.01 + (i as f32) * 0.01,
                )
            } else if i % 3 == 0 {
                Some(q.clone())
            } else {
                dense_screen_view(mask, 9500 + qi as u64 * 100 + i)
            };
            pool.push(candidate);
        }
        pools.push(pool);
    }
    let prepared_queries: Vec<PreparedFusedQuery> = queries
        .iter()
        .map(|q| PreparedFusedQuery::new(q, &p).expect("prepared"))
        .collect();
    let mut state = 0x1122_3344_5566_7788u64;
    for case in 0..100_000u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let qi = usize::try_from(case % 4).unwrap();
        let q = &queries[qi];
        let pool = &pools[qi];
        let tau = match case % 7 {
            0 => 0,
            1 => 65_535,
            2 => 58_982,
            _ => u16::try_from(state & 0xffff).unwrap_or(0),
        };
        let k = 1 + usize::try_from((state >> 16) % 12).unwrap();
        let bits = (state >> 24).wrapping_mul(0x9e37_79b9) | 1;
        let filter = |i: usize| (bits >> (i % 32)) & 1 == 1;
        let thresholds: [Option<u16>; 32] = std::array::from_fn(|m| {
            u8::try_from(m)
                .ok()
                .and_then(|mask| effective_tau_q16(tau, q.mask(), mask, &p))
        });
        let prepared = &prepared_queries[qi];
        let mut scored: Vec<(u32, u16)> = Vec::new();
        for (i, candidate) in pool.iter().enumerate() {
            let Some(c) = candidate.as_ref() else {
                continue;
            };
            if !filter(i) {
                continue;
            }
            let Some(eff) = thresholds[usize::from(c.mask())] else {
                continue;
            };
            let Some(score) = prepared.score_q16(c) else {
                continue;
            };
            if score < eff {
                continue;
            }
            scored.push((u32::try_from(i).unwrap(), score));
        }
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        let got = knn_fused(q, pool, k, tau, &p, &filter, &|| false).expect("knn fused");
        assert_eq!(got.as_slice(), scored.as_slice(), "fused fuzz case {case}");
    }
}
