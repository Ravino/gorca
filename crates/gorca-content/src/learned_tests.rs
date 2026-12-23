// SPDX-License-Identifier: GPL-3.0-or-later
//! Learned operator goldens, shape validation, ranking/semantic-alt and similarity.v3 tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]

use std::sync::Arc;

use serde_json::{Value, json};

use crate::learned::*;
use crate::similarity::{
    CalibratedSpace, SIMILARITY_V2, SIMILARITY_V3_VERSION, SimilarityTable, SpaceId, SymMode,
};
use crate::views::{COMMON_DIM, View, ViewSet};
use crate::weights::*;

const GOLDENS: &str = include_str!("../../../tools/research/representation/content_vectors.json");
const FIXTURE_PACK: &[u8] = include_bytes!("../../gorca-testkit/fixtures/gorca_weights_v1.gwgt");

fn f32_vec(value: &Value) -> Vec<f32> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_f64().expect("number") as f32)
        .collect()
}

fn fixture_operators() -> LearnedOperators {
    let pack = WeightPack::parse(FIXTURE_PACK).expect("fixture pack");
    LearnedOperators::from_pack(Arc::new(pack)).expect("valid learned operators")
}

fn unit_vector(dim: usize, seed: usize) -> Arc<[f32]> {
    let mut raw = Vec::with_capacity(dim);
    for i in 0..dim {
        let v = ((i * 17 + seed * 31) % 23) as f32 - 11.0;
        raw.push(v / 23.0);
    }
    let norm = raw
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    raw.iter()
        .map(|&x| (f64::from(x) / norm) as f32)
        .collect::<Vec<f32>>()
        .into()
}

fn view_set(mask: u8, seed: usize) -> ViewSet {
    let mut vectors: [Option<Arc<[f32]>>; 5] = Default::default();
    for view in View::ALL {
        if mask & view.bit() != 0 {
            vectors[view.index()] = Some(unit_vector(view.dim(), seed + view.index()));
        }
    }
    ViewSet::from_unit_shared(mask, vectors).expect("valid unit views")
}

#[test]
fn fixed_matrix_goldens_match_python_reference() {
    let goldens: Value = serde_json::from_str(GOLDENS).expect("goldens");
    let cases = &goldens["fixed_matrix_cases"];

    let proj = &cases["projection"];
    let input = f32_vec(&proj["input"]);
    let matrix_rows = proj["matrix"].as_array().expect("matrix rows");
    let out_dim = matrix_rows.len();
    let in_dim = input.len();
    let mut matrix = Vec::with_capacity(out_dim * in_dim);
    for row in matrix_rows {
        matrix.extend(f32_vec(row));
    }
    let bias = f32_vec(&proj["bias"]);
    let expected = f32_vec(&proj["expected"]);
    assert_eq!(
        fixed_projection(&input, &matrix, out_dim, in_dim, Some(&bias)).expect("projection"),
        expected
    );
    assert_eq!(
        fixed_projection(&input, &matrix, out_dim, in_dim, None).expect("no bias"),
        vec![4.0, -1.0]
    );
    assert!(fixed_projection(&input, &matrix, out_dim + 1, in_dim, Some(&bias)).is_none());
    assert!(fixed_projection(&[f32::NAN], &[1.0], 1, 1, None).is_none());

    let softmax = &cases["masked_softmax"];
    let logits_value = f32_vec(&softmax["logits"]);
    let logits: [f32; 5] = logits_value.as_slice().try_into().expect("five logits");
    let mask = u8::try_from(softmax["mask"].as_u64().unwrap()).unwrap();
    let soft_expected: Vec<f64> = softmax["expected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let weights = masked_softmax(&logits, mask).expect("softmax");
    for (got, want) in weights.iter().zip(&soft_expected) {
        assert!((got - want).abs() < 1e-15, "{got} vs {want}");
    }
    assert!(masked_softmax(&logits, 0).is_none());
    assert!(masked_softmax(&logits, 0x20).is_none());
    assert!(masked_softmax(&[f32::NAN, 0.0, 0.0, 0.0, 0.0], 1).is_none());

    let attention = &cases["attention"];
    let vector = f32_vec(&attention["vector"]);
    let neighbours_value = attention["neighbours"].as_array().expect("neighbours");
    let neighbours: Vec<Vec<f32>> = neighbours_value.iter().map(f32_vec).collect();
    let neighbour_refs: Vec<&[f32]> = neighbours.iter().map(Vec::as_slice).collect();
    let attn_weights: Vec<f64> = attention["weights"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let beta = u16::try_from(attention["beta_milli"].as_u64().unwrap()).unwrap();
    let matrix_rows = attention["matrix"].as_array().expect("matrix");
    let mut matrix = Vec::new();
    for row in matrix_rows {
        matrix.extend(f32_vec(row));
    }
    let expected = f32_vec(&attention["expected"]);
    assert_eq!(
        fixed_matrix_attention(
            &vector,
            &neighbour_refs,
            &attn_weights,
            beta,
            Some(&matrix),
            true
        )
        .expect("attention"),
        expected
    );
    assert!(
        fixed_matrix_attention(&vector, &neighbour_refs, &attn_weights, 1001, None, true).is_none()
    );
    assert!(
        fixed_matrix_attention(&vector, &neighbour_refs, &[1.0, -1.0], beta, None, true).is_none()
    );
}

#[test]
fn fixture_pack_builds_learned_operators_and_projects_deterministically() {
    let ops = fixture_operators();
    assert_eq!(ops.header().operator_version, LEARNED_OPERATOR_VERSION);
    assert_eq!(ops.pack_id(), "gorca-own-weights-v1");
    assert_eq!(ops.pack_version(), "1.0.0");
    assert_eq!(ops.kind(), PackKind::Own);
    assert_eq!(ops.pack_sha256_hex().len(), 64);
    assert!(ops.similarity_row(SpaceId::Fusion).is_some());
    for space in [
        SpaceId::View(View::Text),
        SpaceId::View(View::Struct),
        SpaceId::View(View::Layout),
        SpaceId::View(View::Code),
        SpaceId::Fusion,
    ] {
        assert!(ops.similarity_row(space).is_some(), "{space:?}");
    }
    let debug = format!("{ops:?}");
    assert!(!debug.contains("projection"));
    assert!(!debug.contains("fusion.logits"));

    let input = unit_vector(View::Text.dim(), 11);
    let p1 = ops.project(View::Text, &input).expect("text projection");
    let p2 = ops
        .project(View::Text, &input)
        .expect("text projection again");
    assert_eq!(p1, p2);
    assert_eq!(p1.len(), COMMON_DIM);
    let norm = p1
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum::<f64>()
        .sqrt();
    assert!((norm - 1.0).abs() < 1e-5, "projected unit norm {norm}");
    assert!(ops.project(View::Text, &[0.0; 4]).is_none());
    assert!(ops.project(View::Ocr, &[0.0; 64]).is_none());

    let set = view_set(0x0F, 3);
    let projected = ops.project_viewset(&set).expect("projected viewset");
    assert_eq!(projected.mask(), 0x0F);
    let fused = projected.fused().expect("learned fused");
    let fused2 = ops.fuse_projected(&projected).expect("fused again");
    assert_eq!(fused, fused2.as_ref());
    assert_eq!(learned_fuse(&ops, &projected), Some(fused2));
    let fused_norm = fused
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum::<f64>()
        .sqrt();
    assert!((fused_norm - 1.0).abs() < 1e-5);
    assert_eq!(projected.fused_arc().as_deref(), Some(fused));
    assert!(projected.get(View::Text).is_some());
    assert!(projected.contains(View::Code));
    assert!(!format!("{projected:?}").contains("f32"));

    let partial = view_set(0x06, 3);
    let projected_partial = ops.project_viewset(&partial).expect("struct+layout");
    assert_eq!(projected_partial.mask(), 0x06);
    assert!(!projected_partial.contains(View::Text));
    assert!(ops.project_viewset(&view_set(0x10, 1)).is_none());
}

#[test]
fn learned_mask_ceiling_and_effective_threshold_are_bounded() {
    let logits = [0.0, 0.5, 0.0, 0.0, 0.0];
    let ceiling = learned_mask_ceiling(&logits, 0x0F, 0x0F).expect("ceiling");
    assert!((ceiling - 1.0).abs() < 1e-12);
    assert!(learned_mask_ceiling(&logits, 0x01, 0x02).is_none());
    assert!(learned_mask_ceiling(&[f32::NAN, 0.0, 0.0, 0.0, 0.0], 1, 1).is_none());
    let eff = learned_effective_tau_q16(60_000, 0x0F, 0x0F, &logits).expect("tau");
    assert_eq!(eff, 60_000);
    let partial = learned_effective_tau_q16(60_000, 0x01, 0x01, &logits).expect("tau");
    assert!(partial <= 60_000);
    assert!(learned_effective_tau_q16(60_000, 0x01, 0x02, &logits).is_none());
}

#[test]
fn learned_rank_and_semantic_alt_are_deterministic_and_fail_closed() {
    let ops = fixture_operators();
    let views: Vec<ViewSet> = (0..6).map(|i| view_set(0x07, i + 1)).collect();
    let projected: Vec<Option<ProjectedViewSet>> =
        views.iter().map(|v| ops.project_viewset(v)).collect();
    let query = projected[0].as_ref().expect("query");
    let candidates: Vec<Option<ProjectedViewSet>> = projected.iter().map(Clone::clone).collect();
    let graph_order = [5u32, 4, 3];
    let ranking = rank_related_v2_learned(
        &ops,
        Some(0),
        query,
        &candidates,
        &|i| i == 5,
        &graph_order,
        false,
        &|| false,
    )
    .expect("ranking");
    assert_eq!(ranking.params_version, LEARNED_RANK_VERSION);
    assert!(!ranking.indices.contains(&0));
    assert!(!ranking.indices.contains(&5));
    assert_eq!(ranking.indices.len(), 4);
    let again = rank_related_v2_learned(
        &ops,
        Some(0),
        query,
        &candidates,
        &|i| i == 5,
        &graph_order,
        false,
        &|| false,
    )
    .expect("ranking again");
    assert_eq!(ranking, again);
    assert!(
        rank_related_v2_learned(
            &ops,
            Some(0),
            query,
            &candidates,
            &|_| false,
            &[],
            false,
            &|| true
        )
        .is_err()
    );

    let phi = |i: usize| u16::try_from(i * 10).unwrap_or(0);
    let alt = ops
        .semantic_alternative(0, &projected, &|i| i != 5, &phi, &|| false)
        .expect("semantic alt");
    let alt2 = semantic_alternative_learned(&ops, 0, &projected, &|i| i != 5, &phi, &|| false)
        .expect("semantic alt again");
    assert_eq!(alt, alt2);
    if let Some(found) = &alt {
        assert_ne!(found.target, 0);
        assert_ne!(found.target, 5);
        assert_eq!(found.kind, crate::semantic::SemanticAltKind::ContentSimilar);
    }
    assert!(
        semantic_alternative_learned(&ops, 99, &projected, &|_| true, &phi, &|| false)
            .expect("out of range")
            .is_none()
    );
    assert!(semantic_alternative_learned(&ops, 0, &projected, &|_| true, &phi, &|| true).is_err());
}

#[test]
fn learned_operator_validation_rejects_missing_tensors_and_bad_values() {
    let pack = WeightPack::parse(FIXTURE_PACK).expect("fixture");
    // Build a header-only minimal pack: parse succeeds, LearnedOperators fails missing tensor.
    let bytes = encode_pack(
        PackKind::Own,
        &json!({
            "format": WEIGHTS_VERSION,
            "kind": "own",
            "operator_version": WEIGHTS_OPERATOR_VERSION,
            "pack_id": "missing",
            "pack_version": "1",
            "feature_schema": "test",
            "encoders": {"text": "HashNgramV1"},
            "contracts": {
                "fusion": "fusion.v1",
                "enrich": "enrich.v1",
                "related": "related.v2",
                "similarity": WEIGHTS_SIMILARITY_VERSION,
            },
            "corpus_id": "test",
            "corpus_sha256": "0".repeat(64),
            "seed": 1,
            "script": "test",
            "git_id": "test",
            "licence": "GPL-3.0-or-later",
            "provenance_note": "test",
            "similarity": {
                "version": WEIGHTS_SIMILARITY_VERSION,
                "entries": [{"space": "fusion", "tau_q16": 1000, "kmax": 16}],
            },
        }),
        &[("probe".to_owned(), vec![1], vec![1.0])],
    )
    .expect("encode");
    let minimal = Arc::new(WeightPack::parse(&bytes).expect("parse"));
    assert!(matches!(
        LearnedOperators::from_pack(minimal),
        Err(WeightsError::MissingTensor(_))
    ));
    let bad_version = encode_pack(
        PackKind::Own,
        &json!({
            "format": WEIGHTS_VERSION,
            "kind": "own",
            "operator_version": "learned.v9",
            "pack_id": "bad-version",
            "pack_version": "1",
            "feature_schema": "test",
            "encoders": {"text": "HashNgramV1"},
            "contracts": {
                "fusion": "fusion.v1",
                "enrich": "enrich.v1",
                "related": "related.v2",
                "similarity": WEIGHTS_SIMILARITY_VERSION,
            },
            "corpus_id": "test",
            "corpus_sha256": "0".repeat(64),
            "seed": 1,
            "script": "test",
            "git_id": "test",
            "licence": "GPL-3.0-or-later",
            "provenance_note": "test",
            "similarity": {
                "version": WEIGHTS_SIMILARITY_VERSION,
                "entries": [{"space": "fusion", "tau_q16": 1000, "kmax": 16}],
            },
        }),
        &[("probe".to_owned(), vec![1], vec![1.0])],
    )
    .expect("encode bad version");
    let err = WeightPack::parse(&bad_version).expect_err("operator version mismatch");
    assert!(matches!(err, WeightsError::UnsupportedOperator(_)));
    let ops = LearnedOperators::from_pack(Arc::new(pack)).expect("operators");
    assert!(ops.similarity_row(SpaceId::Fusion).is_some());
}

#[test]
fn similarity_v2_is_unchanged_and_v3_table_fails_closed_when_uncalibrated() {
    assert_eq!(SIMILARITY_V2.version, "similarity.v2");
    assert_eq!(SIMILARITY_V2.entries.len(), 5);
    assert_eq!(
        SIMILARITY_V2
            .params(SpaceId::Fusion)
            .expect("fusion")
            .tau_q16,
        58_982
    );
    assert_eq!(
        SIMILARITY_V2
            .params(SpaceId::View(View::Text))
            .expect("text")
            .tau_q16,
        19_661
    );
    const ENTRIES: [CalibratedSpace; 2] = [
        CalibratedSpace {
            space: SpaceId::Fusion,
            tau_q16: 12_345,
            kmax: 8,
            mode: SymMode::Directed,
        },
        CalibratedSpace {
            space: SpaceId::View(View::Text),
            tau_q16: 7_777,
            kmax: 16,
            mode: SymMode::Directed,
        },
    ];
    let v3 = SimilarityTable {
        version: SIMILARITY_V3_VERSION,
        entries: &ENTRIES,
    };
    assert_eq!(
        v3.params(SpaceId::Fusion).expect("v3 fusion").tau_q16,
        12_345
    );
    assert_eq!(
        v3.params(SpaceId::Fusion).expect("v3 fusion").version,
        "similarity.v3"
    );
    assert!(v3.params(SpaceId::View(View::Struct)).is_none());
    let wrong = SimilarityTable {
        version: "similarity.v1",
        entries: &ENTRIES,
    };
    assert!(wrong.params(SpaceId::Fusion).is_none());
    let empty = SimilarityTable {
        version: "",
        entries: &ENTRIES,
    };
    assert!(empty.params(SpaceId::Fusion).is_none());
    assert!(SIMILARITY_V2.params(SpaceId::Fusion).is_some());
}

#[test]
fn learned_enrichment_rejects_invalid_query_and_handles_missing_views() {
    let ops = fixture_operators();
    let query = view_set(0x06, 2);
    let projected = ops.project_viewset(&query).expect("query");
    assert_eq!(projected.mask(), 0x06);
    assert!(projected.get(View::Text).is_none());
    let candidate = ops.project_viewset(&view_set(0x0F, 7)).expect("cand");
    let candidates = [Some(projected.clone()), Some(candidate)];
    let ranking = rank_related_v2_learned(
        &ops,
        Some(0),
        &projected,
        &candidates,
        &|_| false,
        &[],
        true,
        &|| false,
    )
    .expect("ranking");
    assert_eq!(ranking.indices, vec![1]);
    assert!(ranking.partial);
}
