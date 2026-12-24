// SPDX-License-Identifier: GPL-3.0-or-later
//! Learned v2 pack (`gorca.weights.v2`/`learned.v2`/`similarity.v4`) and offline 2-hop tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]

use std::sync::Arc;

use serde_json::{Value, json};

use crate::learned::*;
use crate::semantic::*;
use crate::similarity::*;
use crate::views::{View, ViewSet};
use crate::weights::*;

const V1: &[u8] = include_bytes!("../../gorca-testkit/fixtures/gorca_weights_v1.gwgt");
const V2: &[u8] = include_bytes!("../../gorca-testkit/fixtures/gorca_weights_v2.gwgt");

fn tensors_of(pack: &WeightPack) -> Vec<(String, Vec<u32>, Vec<f32>)> {
    pack.header()
        .tensors
        .iter()
        .map(|spec| {
            (
                spec.id.clone(),
                spec.dims.clone(),
                pack.tensor(&spec.id).expect("tensor").as_slice().to_vec(),
            )
        })
        .collect()
}

fn v2_header_from(pack: &WeightPack) -> Value {
    let h = pack.header();
    let entries: Vec<Value> = h
        .similarity
        .iter()
        .map(|row| {
            json!({
                "space": row.space.name(),
                "tau_q16": row.tau_q16,
                "kmax": row.kmax,
            })
        })
        .collect();
    json!({
        "format": WEIGHTS_VERSION_V2,
        "kind": "own",
        "operator_version": WEIGHTS_OPERATOR_VERSION_V2,
        "pack_id": h.pack_id,
        "pack_version": "2.0.0",
        "feature_schema": h.feature_schema,
        "encoders": h.encoders,
        "contracts": {
            "fusion": "fusion.v1",
            "enrich": "enrich.v1",
            "related": "related.v2",
            "similarity": WEIGHTS_SIMILARITY_VERSION_V2,
        },
        "corpus_id": h.corpus_id,
        "corpus_sha256": h.corpus_sha256,
        "seed": h.seed,
        "script": h.script,
        "git_id": h.git_id,
        "licence": h.licence,
        "provenance_note": h.provenance_note,
        "similarity": {
            "version": WEIGHTS_SIMILARITY_VERSION_V2,
            "entries": entries,
        },
    })
}

fn unit_vector(dim: usize, seed: usize) -> Arc<[f32]> {
    let mut raw = Vec::with_capacity(dim);
    for i in 0..dim {
        raw.push((((i * 17 + seed * 31) % 23) as f32 - 11.0) / 23.0);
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
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if mask & view.bit() != 0 {
            vectors[view.index()] = Some(unit_vector(view.dim(), seed + view.index()));
        }
    }
    ViewSet::from_unit_shared(mask, vectors).expect("viewset")
}

#[test]
fn v2_pack_parses_exposes_v4_and_operators_validate() {
    let v1 = WeightPack::parse(V1).expect("v1");
    assert_eq!(v1.header().format_version, WEIGHTS_FORMAT_VERSION);
    assert_eq!(v1.header().format_name(), WEIGHTS_VERSION);
    assert_eq!(v1.header().operator_version, "learned.v1");
    assert_eq!(v1.header().similarity_version, "similarity.v3");
    let v2 = WeightPack::parse(V2).expect("v2 fixture parses");
    assert_eq!(v2.header().format_version, WEIGHTS_FORMAT_VERSION_V2);
    assert_eq!(v2.header().format_name(), WEIGHTS_VERSION_V2);
    assert_eq!(v2.header().operator_version, "learned.v2");
    assert_eq!(v2.header().similarity_version, "similarity.v4");
    assert_eq!(v2.header().tensors.len(), 27);
    let ops = LearnedOperators::from_pack(Arc::new(v2)).expect("v2 operators");
    assert!(ops.is_v2());
    assert_eq!(ops.operator_version(), "learned.v2");
    assert_eq!(ops.rank_version(), LEARNED_RANK_VERSION_V2);
    assert_eq!(
        ops.similarity_row(SpaceId::Fusion).expect("fusion").tau_q16,
        45_875
    );
    let again = WeightPack::parse(V2).expect("again");
    assert_eq!(
        WeightPack::parse(V2).expect("parse").sha256(),
        again.sha256()
    );
    let summary = verify_weights_bytes(V2).expect("summary");
    assert_eq!(summary.tensor_count, 27);
}

#[test]
fn v2_encoder_is_deterministic_and_roundtrips() {
    let v1 = WeightPack::parse(V1).expect("v1");
    let header = v2_header_from(&v1);
    let tensors = tensors_of(&v1);
    let bytes = encode_pack_v2(PackKind::Own, &header, &tensors).expect("encode v2");
    let again = encode_pack_v2(PackKind::Own, &header, &tensors).expect("encode again");
    assert_eq!(bytes, again);
    assert_eq!(&bytes[..4], WEIGHTS_MAGIC);
    assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2);
    let pack = WeightPack::parse(&bytes).expect("parse encoded v2");
    assert_eq!(pack.header().format_version, 2);
    assert_eq!(pack.header().similarity_version, "similarity.v4");
}

#[test]
fn v2_requires_attention_and_rejects_version_mismatch() {
    let v1 = WeightPack::parse(V1).expect("v1");
    let tensors = tensors_of(&v1);
    let header = v2_header_from(&v1);
    // Header-only minimal v2 pack fails operator validation on missing tensors.
    let minimal = encode_pack_v2(
        PackKind::Own,
        &json!({
            "format": WEIGHTS_VERSION_V2,
            "kind": "own",
            "operator_version": WEIGHTS_OPERATOR_VERSION_V2,
            "pack_id": "minimal-v2",
            "pack_version": "2.0.0",
            "feature_schema": "test",
            "encoders": {"text": "HashNgramV1"},
            "contracts": {
                "fusion": "fusion.v1",
                "enrich": "enrich.v1",
                "related": "related.v2",
                "similarity": WEIGHTS_SIMILARITY_VERSION_V2,
            },
            "corpus_id": "test",
            "corpus_sha256": "0".repeat(64),
            "seed": 1,
            "script": "test",
            "git_id": "test",
            "licence": "GPL-3.0-or-later",
            "provenance_note": "test",
            "similarity": {
                "version": WEIGHTS_SIMILARITY_VERSION_V2,
                "entries": [{"space": "fusion", "tau_q16": 1000, "kmax": 16}],
            },
        }),
        &[("probe".to_owned(), vec![1], vec![1.0])],
    )
    .expect("encode minimal");
    let minimal = Arc::new(WeightPack::parse(&minimal).expect("parse minimal"));
    assert!(matches!(
        LearnedOperators::from_pack(minimal),
        Err(WeightsError::MissingTensor(_))
    ));
    // v2 requires attention.W/a for every view.
    let without_attention: Vec<_> = tensors
        .iter()
        .filter(|(id, _, _)| !id.starts_with("attention."))
        .cloned()
        .collect();
    let bytes = encode_pack_v2(PackKind::Own, &header, &without_attention).expect("encode");
    let pack = Arc::new(WeightPack::parse(&bytes).expect("parse"));
    assert!(matches!(
        LearnedOperators::from_pack(pack),
        Err(WeightsError::MissingTensor(_))
    ));
    // A v2 header claiming v3 similarity fails closed at header validation.
    let mut bad = header;
    bad["contracts"]["similarity"] = json!(WEIGHTS_SIMILARITY_VERSION);
    bad["similarity"]["version"] = json!(WEIGHTS_SIMILARITY_VERSION);
    let bytes = encode_pack_v2(PackKind::Own, &bad, &without_attention).expect("encode bad");
    assert_eq!(
        WeightPack::parse(&bytes),
        Err(WeightsError::InvalidHeader("incompatible contract version"))
    );
    // v1 header claiming learned.v2 fails closed.
    let mut bad_op = v2_header_from(&v1);
    bad_op["format"] = json!(WEIGHTS_VERSION);
    bad_op["contracts"]["similarity"] = json!(WEIGHTS_SIMILARITY_VERSION);
    bad_op["similarity"]["version"] = json!(WEIGHTS_SIMILARITY_VERSION);
    let bytes = encode_pack(PackKind::Own, &bad_op, &without_attention).expect("encode bad op");
    assert_eq!(
        WeightPack::parse(&bytes),
        Err(WeightsError::UnsupportedOperator("learned.v2".to_owned()))
    );
}

#[test]
fn degtyar_adapter_v2_validation_path_uses_same_loader() {
    let v1 = WeightPack::parse(V1).expect("v1");
    let mut header = v2_header_from(&v1);
    header["kind"] = json!("degtyar_adapter");
    // Adapter fixture uses the v2 fixture tensors (attention included) by reading V2.
    let v2 = WeightPack::parse(V2).expect("v2");
    let adapter_header = {
        let h = v2.header();
        let entries: Vec<Value> = h
            .similarity
            .iter()
            .map(|row| {
                json!({
                    "space": row.space.name(),
                    "tau_q16": row.tau_q16,
                    "kmax": row.kmax,
                })
            })
            .collect();
        json!({
            "format": WEIGHTS_VERSION_V2,
            "kind": "degtyar_adapter",
            "operator_version": WEIGHTS_OPERATOR_VERSION_V2,
            "pack_id": "degtyar-adapter-fixture",
            "pack_version": "2.0.0",
            "feature_schema": h.feature_schema,
            "encoders": h.encoders,
            "contracts": {
                "fusion": "fusion.v1",
                "enrich": "enrich.v1",
                "related": "related.v2",
                "similarity": WEIGHTS_SIMILARITY_VERSION_V2,
            },
            "corpus_id": "external.adapter.fixture",
            "corpus_sha256": "0".repeat(64),
            "seed": 0,
            "script": "external/degtyar-adapter",
            "git_id": "external",
            "licence": "GPL-3.0-or-later",
            "provenance_note": "external Degtyar adapter validation fixture; mapped tensors only",
            "similarity": {
                "version": WEIGHTS_SIMILARITY_VERSION_V2,
                "entries": entries,
            },
        })
    };
    let bytes = encode_pack_v2(PackKind::DegtyarAdapter, &adapter_header, &tensors_of(&v2))
        .expect("adapter encode");
    let pack = WeightPack::parse(&bytes).expect("adapter parse");
    assert_eq!(pack.kind(), PackKind::DegtyarAdapter);
    let ops = LearnedOperators::from_pack(Arc::new(pack)).expect("adapter operators");
    assert!(ops.is_v2());
    // Missing/degraded adapter tensors fall back fail-closed.
    let short: Vec<_> = tensors_of(&v2).into_iter().take(5).collect();
    let bytes =
        encode_pack_v2(PackKind::DegtyarAdapter, &adapter_header, &short).expect("short encode");
    let pack = Arc::new(WeightPack::parse(&bytes).expect("short parse"));
    assert!(LearnedOperators::from_pack(pack).is_err());
}

#[test]
fn v2_ranking_matches_v1_for_full_view_queries() {
    let v1_ops =
        LearnedOperators::from_pack(Arc::new(WeightPack::parse(V1).expect("v1"))).expect("v1 ops");
    let v2_ops =
        LearnedOperators::from_pack(Arc::new(WeightPack::parse(V2).expect("v2"))).expect("v2 ops");
    let views = [view_set(0x0F, 0), view_set(0x0F, 1), view_set(0x0F, 2)];
    let projected_v1: Vec<_> = views
        .iter()
        .map(|v| Some(v1_ops.project_viewset(v).expect("project")))
        .collect();
    let projected_v2: Vec<_> = views
        .iter()
        .map(|v| Some(v2_ops.project_viewset(v).expect("project")))
        .collect();
    let r1 = rank_related_v2_learned(
        &v1_ops,
        Some(0),
        projected_v1[0].as_ref().expect("q"),
        &projected_v1,
        &|_| false,
        &[],
        false,
        &|| false,
    )
    .expect("v1 rank");
    let r2 = rank_related_v2_learned(
        &v2_ops,
        Some(0),
        projected_v2[0].as_ref().expect("q"),
        &projected_v2,
        &|_| false,
        &[],
        false,
        &|| false,
    )
    .expect("v2 rank");
    assert_eq!(r1.indices, r2.indices);
    assert_eq!(r1.inferred_mask, r2.inferred_mask);
    assert_eq!(r1.params_version, LEARNED_RANK_VERSION);
    assert_eq!(r2.params_version, LEARNED_RANK_VERSION_V2);
}

#[test]
fn similarity_v4_fails_closed_when_uncalibrated() {
    assert_eq!(SIMILARITY_V4.version, "similarity.v4");
    assert!(SIMILARITY_V4.params(SpaceId::Fusion).is_some());
    let legacy = SimilarityTable {
        version: SIMILARITY_V2.version,
        entries: &SIMILARITY_V2_ENTRIES,
    };
    assert!(legacy.params(SpaceId::Fusion).is_some());
    let wrong = SimilarityTable {
        version: "similarity.v5",
        entries: &SIMILARITY_V4_ENTRIES,
    };
    assert!(wrong.params(SpaceId::Fusion).is_none());
    let empty = SimilarityTable {
        version: "",
        entries: &SIMILARITY_V4_ENTRIES,
    };
    assert!(empty.params(SpaceId::Fusion).is_none());
}

#[test]
fn offline_two_hop_alternative_is_not_the_runtime_one_hop_path() {
    // Bridge view 1 is similar to query 0 and target 2; target 2 is only reachable via 1.
    let q = view_set(0x01, 0);
    let bridge = view_set(0x01, 0);
    let target = view_set(0x01, 0);
    let views = vec![Some(q), Some(bridge), Some(target)];
    let table = SIMILARITY_V4;
    let fuse = crate::fusion::FuseParams::v1();
    let mut params = SemanticAltParams::v1();
    params.max_content_hops = 2;
    let eligible = |i: usize| i == 2 || i == 1;
    let phi = |_: usize| 0u16;
    let alt = semantic_alternative_two_hop_offline(
        0,
        &views,
        &eligible,
        &phi,
        &params,
        &table,
        &fuse,
        &|| false,
    )
    .expect("offline two-hop");
    assert!(alt.is_some());
    // Runtime one-content-hop still rejects max_content_hops > 1.
    assert_eq!(
        semantic_alternative(
            0,
            &views,
            &eligible,
            &phi,
            &params,
            &table,
            &fuse,
            &crate::enrich::EnrichParams::v1(),
            &|| false,
        ),
        Err(crate::error::ContentError::UnsupportedHops)
    );
    let mut one = SemanticAltParams::v1();
    one.max_content_hops = 3;
    assert_eq!(
        semantic_alternative_two_hop_offline(
            0,
            &views,
            &eligible,
            &phi,
            &one,
            &table,
            &fuse,
            &|| false,
        ),
        Err(crate::error::ContentError::InvalidParams)
    );
}

#[test]
fn v2_attention_uses_w_and_a_during_enrichment() {
    let v2 = WeightPack::parse(V2).expect("v2 fixture");
    let header = v2_header_from(&v2);
    let base = LearnedOperators::from_pack(Arc::new(v2.clone())).expect("base ops");
    let query = view_set(0x0E, 0); // missing Text
    let candidates = [
        view_set(0x0F, 1),
        view_set(0x0F, 2),
        view_set(0x0F, 3),
        view_set(0x0F, 4),
    ];
    let project = |ops: &LearnedOperators| {
        let q = ops.project_viewset(&query).expect("project query");
        let cands: Vec<_> = candidates
            .iter()
            .map(|v| Some(ops.project_viewset(v).expect("project cand")))
            .collect();
        rank_related_v2_learned(ops, None, &q, &cands, &|_| false, &[], false, &|| false)
            .expect("rank")
    };
    let uniform = project(&base);
    assert!(uniform.inferred_mask & 0x01 != 0, "text inferred");

    // Zeroing W_text makes the projected neighbour views zero, so no text view is inferred:
    // proves the v2 attention matrix path is exercised during enrichment.
    let mut zero_w = tensors_of(&v2);
    for (id, dims, values) in &mut zero_w {
        if id == "attention.W.text" {
            assert_eq!(dims, &vec![512, 512]);
            values.fill(0.0);
        }
    }
    let bytes = encode_pack_v2(PackKind::Own, &header, &zero_w).expect("encode");
    let zero_ops = LearnedOperators::from_pack(Arc::new(WeightPack::parse(&bytes).expect("parse")))
        .expect("ops");
    let zeroed = project(&zero_ops);
    assert_eq!(zeroed.inferred_mask & 0x01, 0, "zero W infers no text view");

    // A nonzero attention vector changes the attention weights deterministically and still
    // produces the same deterministic result on repeat.
    let mut shaped_a = tensors_of(&v2);
    for (id, dims, values) in &mut shaped_a {
        if id == "attention.a.text" {
            assert_eq!(dims, &vec![512]);
            for (i, v) in values.iter_mut().enumerate() {
                *v = if i % 2 == 0 { 0.05 } else { -0.05 };
            }
        }
    }
    let bytes = encode_pack_v2(PackKind::Own, &header, &shaped_a).expect("encode a");
    let a_ops = LearnedOperators::from_pack(Arc::new(WeightPack::parse(&bytes).expect("parse")))
        .expect("ops a");
    let with_a = project(&a_ops);
    assert!(with_a.inferred_mask & 0x01 != 0);
    assert_eq!(with_a, project(&a_ops));
}
