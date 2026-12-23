// SPDX-License-Identifier: GPL-3.0-or-later
//! Evidence gates for the 0.8f own weights pack (`gorca.weights.v1` / learned v1).
//!
//! Runs the same synthetic multiview corpus and degraded-query subsets as the 0.7 CB5 gate,
//! compares closed-form `related.v2` with learned `related.v2+learned.v1`, and prints one
//! `GATE_W1 {...}` JSON marker with **separate in-sample (train clusters) and held-out
//! (held-out clusters) metrics**. In-sample values are training-selected; only held-out
//! values, including the no-enrichment baseline CI from the Python report, are gate
//! evidence. This test reports both splits and asserts their internal consistency; the
//! release LC-G7 qualification check lives in `tests/harness/layers/gate_runner.py`, which
//! reads `pack_gate_qualified` from the marker and marks LC-G7 partial when it is false.
//! Synthetic fixture corpus: no external data.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::disallowed_methods,
    clippy::print_stdout,
    clippy::too_many_arguments
)]

use std::sync::Arc;

use gorca_content::{
    EnrichParams, FuseParams, LearnedOperators, ProjectedViewSet, RelatedQuery, RelatedV2Params,
    SIMILARITY_V2, View, ViewSet, WeightPack, mrr_at_k, precision_at_k, rank_related_v2,
    rank_related_v2_learned, recall_at_k,
};
use gorca_features::{
    Candidate, DefaultPrivacyPolicy, HmacSha256, SessionKey, ViewsOutcome, encode_views,
};
use gorca_model::fact::ContentKey;
use serde_json::{Value, json};

const PACK: &[u8] = include_bytes!("../fixtures/gorca_weights_v1.gwgt");
const TRAIN_CLUSTERS: [u64; 4] = [0, 2, 4, 6];
const HELDOUT_CLUSTERS: [u64; 4] = [1, 3, 5, 7];

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).expect("fixture readable"))
        .expect("fixture json")
}

fn session() -> SessionKey {
    SessionKey::from_bytes([0x5a; 32])
}

fn mask_of(node: &Value) -> u8 {
    let mut mask = 0u8;
    for m in node["modalities"].as_array().expect("modalities") {
        mask |= match m.as_str().expect("modality") {
            "text" => 1 << 0,
            "structure" => 1 << 1,
            "layout" => 1 << 2,
            "code" => 1 << 3,
            other => panic!("unknown modality {other}"),
        };
    }
    mask
}

fn encode_node(
    node: &Value,
    hasher: HmacSha256,
    session: &SessionKey,
    policy: DefaultPrivacyPolicy,
) -> (Option<ViewSet>, Option<ContentKey>, Option<ContentKey>) {
    let role = u16::try_from(node["role"].as_u64().unwrap_or(0)).unwrap_or(0);
    let candidate = Candidate {
        role,
        flags: u16::try_from(node["flags"].as_u64().unwrap_or(0)).unwrap_or(0),
        depth: u8::try_from(node["depth"].as_u64().unwrap_or(0)).unwrap_or(0),
        children: u16::try_from(node["children"].as_u64().unwrap_or(0)).unwrap_or(0),
        app_class: u32::try_from(node["app_class"].as_u64().unwrap_or(0)).unwrap_or(0),
        bounds: node.get("bounds").and_then(Value::as_array).map(|a| {
            let mut b = [0i16; 4];
            for (i, v) in a.iter().take(4).enumerate() {
                b[i] = i16::try_from(v.as_i64().unwrap_or(0)).unwrap_or(0);
            }
            b
        }),
        name: node.get("name").and_then(Value::as_str),
        desc: node.get("desc").and_then(Value::as_str),
        text: node.get("text").and_then(Value::as_str),
        code: node.get("code").and_then(Value::as_str),
        ..Candidate::default()
    };
    let ViewsOutcome::Views(mv) = encode_views(&hasher, session, &policy, &candidate) else {
        return (None, None, None);
    };
    let want = mask_of(node);
    let mut vectors: [Option<Arc<[f32]>>; 5] = Default::default();
    if want & (1 << 0) != 0 {
        vectors[View::Text.index()] = mv.text.as_ref().map(|v| Arc::clone(&v.vector));
    }
    if want & (1 << 1) != 0 {
        vectors[View::Struct.index()] = mv.structure.as_ref().map(|v| Arc::clone(&v.vector));
    }
    if want & (1 << 2) != 0 {
        vectors[View::Layout.index()] = mv.layout.as_ref().map(|v| Arc::clone(&v.vector));
    }
    if want & (1 << 3) != 0 {
        vectors[View::Code.index()] = mv.code.as_ref().map(|v| Arc::clone(&v.vector));
    }
    let actual_mask = (0..4).fold(0u8, |m, i| {
        if vectors[i].is_some() {
            m | (1 << i)
        } else {
            m
        }
    });
    let viewset = if actual_mask == 0 {
        None
    } else {
        Some(ViewSet::from_unit_shared(actual_mask, vectors).expect("valid encoded viewset"))
    };
    (
        viewset,
        mv.text.as_ref().map(|v| v.key),
        mv.code.as_ref().map(|v| v.key),
    )
}

fn query_with_mask(base: &ViewSet, desired: u8) -> Option<ViewSet> {
    let mut vectors: [Option<Arc<[f32]>>; 5] = Default::default();
    let mut mask = 0u8;
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if desired & view.bit() == 0 || !base.contains(view) {
            continue;
        }
        let data: Arc<[f32]> = base.get(view)?.to_vec().into();
        vectors[view.index()] = Some(data);
        mask |= view.bit();
    }
    if mask == 0 {
        None
    } else {
        ViewSet::from_unit_shared(mask, vectors).ok()
    }
}

fn split_allows(nodes: &[Value], index: usize, split: &str) -> bool {
    let cluster = nodes[index]["cluster"].as_u64().unwrap_or(u64::MAX);
    match split {
        "in_sample" => TRAIN_CLUSTERS.contains(&cluster),
        "held_out" => HELDOUT_CLUSTERS.contains(&cluster),
        "all_nodes" => true,
        other => panic!("unknown evaluation split {other}"),
    }
}

fn subset_queries(
    nodes: &[Value],
    views: &[Option<ViewSet>],
    split: &str,
    subset: &str,
) -> Vec<(usize, ViewSet)> {
    let non_dup = views.len() - 2;
    let mut out = Vec::new();
    for i in 0..non_dup {
        let kind = nodes[i]["kind"].as_str().unwrap_or("");
        let Some(base) = views[i].as_ref() else {
            continue;
        };
        let wanted: Option<(bool, u8)> = match subset {
            "all" => Some((true, base.mask())),
            "text_rich" => Some((
                matches!(
                    kind,
                    "anchor" | "text_rich" | "text_rich2" | "described" | "code"
                ),
                base.mask(),
            )),
            "textless" => Some((kind == "textless", 0x06)),
            "mixed" => Some((kind == "code", 0x09)),
            "degraded" => match kind {
                "textless" => Some((true, 0x06)),
                "code" => Some((true, 0x0C)),
                "text_rich" => Some((true, 0x01)),
                _ => None,
            },
            _ => None,
        };
        let Some((selected, desired)) = wanted else {
            continue;
        };
        if !selected {
            continue;
        }
        if let Some(q) = query_with_mask(base, desired) {
            out.push((i, q));
        }
    }
    out.retain(|(i, _)| split_allows(nodes, *i, split));
    out
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn mean_ci(deltas: &[f64]) -> Value {
    let n = deltas.len();
    if n == 0 {
        return json!({"n": 0, "mean": 0.0, "ci95_low": 0.0, "ci95_high": 0.0});
    }
    let mean = deltas.iter().sum::<f64>() / n as f64;
    let var = deltas
        .iter()
        .map(|d| {
            let x = d - mean;
            x * x
        })
        .sum::<f64>()
        / (n as f64).max(1.0);
    let se = (var / n as f64).sqrt();
    json!({
        "n": n,
        "mean": mean,
        "ci95_low": mean - 1.96 * se,
        "ci95_high": mean + 1.96 * se,
    })
}

fn eval_v2(
    nodes: &[Value],
    views: &[Option<ViewSet>],
    text_keys: &[Option<ContentKey>],
    code_keys: &[Option<ContentKey>],
    split: &str,
    subset: &str,
    language: Option<&str>,
) -> (Value, Vec<f64>, Vec<f64>) {
    let non_dup = views.len() - 2;
    let mut queries = subset_queries(nodes, views, split, subset);
    if let Some(lang) = language {
        queries.retain(|(i, _)| nodes[*i]["lang"].as_str() == Some(lang));
    }
    let mut mrr10 = Vec::new();
    let mut p5 = Vec::new();
    let mut p10 = Vec::new();
    let mut recall10 = Vec::new();
    let mut inferred = 0usize;
    for (qi, q) in &queries {
        let qi = *qi;
        let cluster = nodes[qi]["cluster"].as_u64().unwrap_or(u64::MAX);
        let relevant: Vec<u32> = (0..non_dup)
            .filter(|&i| i != qi && nodes[i]["cluster"].as_u64() == Some(cluster))
            .map(|i| i as u32)
            .collect();
        let qt = text_keys[qi];
        let qc = code_keys[qi];
        let excluded = |i: usize| {
            i >= non_dup
                || (qt.is_some() && text_keys[i] == qt)
                || (qc.is_some() && code_keys[i] == qc)
        };
        let req = RelatedQuery {
            query_index: Some(u32::try_from(qi).unwrap_or(u32::MAX)),
            query: q,
            candidates: views,
            excluded: &excluded,
            graph_order: &[],
            partial: false,
        };
        let ranking = rank_related_v2(
            &req,
            &SIMILARITY_V2,
            &FuseParams::v1(),
            &EnrichParams::v1(),
            &RelatedV2Params::v2(),
            &|| false,
        )
        .expect("v2 ranking");
        if ranking.inferred_mask != 0 {
            inferred += 1;
        }
        mrr10.push(mrr_at_k(&ranking.indices, &relevant, 10));
        p5.push(precision_at_k(&ranking.indices, &relevant, 5));
        p10.push(precision_at_k(&ranking.indices, &relevant, 10));
        recall10.push(recall_at_k(&ranking.indices, &relevant, 10));
    }
    let row = json!({
        "n": queries.len(),
        "mrr10": mean(&mrr10),
        "p5": mean(&p5),
        "p10": mean(&p10),
        "recall10": mean(&recall10),
        "inferred_queries": inferred,
    });
    (row, mrr10, p5)
}

fn eval_learned(
    ops: &LearnedOperators,
    nodes: &[Value],
    views: &[Option<ViewSet>],
    projected: &[Option<ProjectedViewSet>],
    text_keys: &[Option<ContentKey>],
    code_keys: &[Option<ContentKey>],
    split: &str,
    subset: &str,
    language: Option<&str>,
) -> (Value, Vec<f64>, Vec<f64>) {
    let non_dup = views.len() - 2;
    let mut queries = subset_queries(nodes, views, split, subset);
    if let Some(lang) = language {
        queries.retain(|(i, _)| nodes[*i]["lang"].as_str() == Some(lang));
    }
    let mut mrr10 = Vec::new();
    let mut p5 = Vec::new();
    let mut p10 = Vec::new();
    let mut recall10 = Vec::new();
    let mut inferred = 0usize;
    for (qi, q) in &queries {
        let qi = *qi;
        let Some(q_projected) = ops.project_viewset(q) else {
            continue;
        };
        let cluster = nodes[qi]["cluster"].as_u64().unwrap_or(u64::MAX);
        let relevant: Vec<u32> = (0..non_dup)
            .filter(|&i| i != qi && nodes[i]["cluster"].as_u64() == Some(cluster))
            .map(|i| i as u32)
            .collect();
        let qt = text_keys[qi];
        let qc = code_keys[qi];
        let excluded = |i: usize| {
            i >= non_dup
                || (qt.is_some() && text_keys[i] == qt)
                || (qc.is_some() && code_keys[i] == qc)
        };
        let ranking = rank_related_v2_learned(
            ops,
            Some(u32::try_from(qi).unwrap_or(u32::MAX)),
            &q_projected,
            projected,
            &excluded,
            &[],
            false,
            &|| false,
        )
        .expect("learned ranking");
        if ranking.inferred_mask != 0 {
            inferred += 1;
        }
        mrr10.push(mrr_at_k(&ranking.indices, &relevant, 10));
        p5.push(precision_at_k(&ranking.indices, &relevant, 5));
        p10.push(precision_at_k(&ranking.indices, &relevant, 10));
        recall10.push(recall_at_k(&ranking.indices, &relevant, 10));
    }
    let row = json!({
        "n": queries.len(),
        "mrr10": mean(&mrr10),
        "p5": mean(&p5),
        "p10": mean(&p10),
        "recall10": mean(&recall10),
        "inferred_queries": inferred,
    });
    (row, mrr10, p5)
}

fn nearest_neighbour_accuracy(
    nodes: &[Value],
    items: &[Option<ProjectedViewSet>],
    query_mask: u8,
    split: &str,
) -> Value {
    let mut hits = 0usize;
    let mut total = 0usize;
    for i in 0..items.len() - 2 {
        if !split_allows(nodes, i, split) {
            continue;
        }
        let Some(q) = items[i].as_ref() else { continue };
        let wanted = q.mask() & query_mask;
        if wanted == 0 {
            continue;
        }
        let mut best: Option<(u16, usize)> = None;
        for (j, cand) in items.iter().enumerate() {
            if j == i || j >= items.len() - 2 {
                continue;
            }
            let Some(cand) = cand.as_ref() else { continue };
            let (Some(a), Some(b)) = (q.fused(), cand.fused()) else {
                continue;
            };
            let score = gorca_content::cos_q16(a, b);
            if best.is_none_or(|(cur, _)| score > cur) {
                best = Some((score, j));
            }
        }
        if let Some((_, j)) = best {
            total += 1;
            if nodes[j]["cluster"] == nodes[i]["cluster"] {
                hits += 1;
            }
        }
    }
    json!({"hits": hits, "n": total, "accuracy": if total == 0 { 0.0 } else { hits as f64 / total as f64 }})
}

fn nearest_neighbour_v2(nodes: &[Value], views: &[Option<ViewSet>], split: &str) -> Value {
    // Baseline 1-NN over raw fused cosines (learner-independent control).
    let mut hits = 0usize;
    let mut total = 0usize;
    for i in 0..views.len() - 2 {
        if !split_allows(nodes, i, split) {
            continue;
        }
        let Some(q) = views[i].as_ref() else { continue };
        let mut best: Option<(u16, usize)> = None;
        for (j, cand) in views.iter().enumerate() {
            if j == i || j >= views.len() - 2 {
                continue;
            }
            let Some(c) = cand.as_ref() else { continue };
            let score = gorca_content::fused_cos_q16(q, c, &FuseParams::v1());
            if best.is_none_or(|(cur, _)| score > cur) {
                best = Some((score, j));
            }
        }
        if let Some((_, j)) = best {
            total += 1;
            if nodes[j]["cluster"] == nodes[i]["cluster"] {
                hits += 1;
            }
        }
    }
    json!({"hits": hits, "n": total, "accuracy": if total == 0 { 0.0 } else { hits as f64 / total as f64 }})
}

fn evaluate_split(
    ops: &LearnedOperators,
    nodes: &[Value],
    views: &[Option<ViewSet>],
    projected: &[Option<ProjectedViewSet>],
    text_keys: &[Option<ContentKey>],
    code_keys: &[Option<ContentKey>],
    split: &str,
) -> Value {
    let mut subsets = serde_json::Map::new();
    for subset in ["all", "text_rich", "textless", "mixed", "degraded"] {
        let (v2, v2_mrr, v2_p5) = eval_v2(nodes, views, text_keys, code_keys, split, subset, None);
        let (v3, v3_mrr, v3_p5) = eval_learned(
            ops, nodes, views, projected, text_keys, code_keys, split, subset, None,
        );
        let deltas: Vec<f64> = v3_mrr.iter().zip(&v2_mrr).map(|(a, b)| a - b).collect();
        let p5_deltas: Vec<f64> = v3_p5.iter().zip(&v2_p5).map(|(a, b)| a - b).collect();
        subsets.insert(
            subset.to_owned(),
            json!({
                "v2": v2,
                "v3": v3,
                "mrr10_delta": mean_ci(&deltas),
                "p5_delta": mean_ci(&p5_deltas),
            }),
        );
    }
    let mut languages = serde_json::Map::new();
    for lang in ["en", "ru"] {
        let (v2, v2_mrr, v2_p5) =
            eval_v2(nodes, views, text_keys, code_keys, split, "all", Some(lang));
        let (v3, v3_mrr, v3_p5) = eval_learned(
            ops,
            nodes,
            views,
            projected,
            text_keys,
            code_keys,
            split,
            "all",
            Some(lang),
        );
        let deltas: Vec<f64> = v3_mrr.iter().zip(&v2_mrr).map(|(a, b)| a - b).collect();
        let p5_deltas: Vec<f64> = v3_p5.iter().zip(&v2_p5).map(|(a, b)| a - b).collect();
        languages.insert(
            lang.to_owned(),
            json!({
                "v2": v2,
                "v3": v3,
                "mrr10_delta": mean_ci(&deltas),
                "p5_delta": mean_ci(&p5_deltas),
            }),
        );
    }
    let one_nn_v2 = nearest_neighbour_v2(nodes, views, split);
    let one_nn_v3 = nearest_neighbour_accuracy(nodes, projected, 0xFF, split);
    json!({
        "subsets": subsets,
        "languages": languages,
        "one_nn": {"v2": one_nn_v2, "v3": one_nn_v3},
    })
}

fn split_checks(metrics: &Value, min_degraded_n: u64) -> Value {
    let subsets = &metrics["subsets"];
    let languages = &metrics["languages"];
    let text_rich_v2 = &subsets["text_rich"]["v2"];
    let text_rich_v3 = &subsets["text_rich"]["v3"];
    let mut checks = serde_json::Map::new();
    checks.insert(
        "text_rich_p5_floor_0_60".to_owned(),
        json!(text_rich_v3["p5"].as_f64().unwrap_or(0.0) >= 0.60),
    );
    checks.insert(
        "text_rich_p5_no_regression".to_owned(),
        json!(
            text_rich_v3["p5"].as_f64().unwrap_or(0.0)
                >= text_rich_v2["p5"].as_f64().unwrap_or(1.0)
        ),
    );
    checks.insert(
        "text_rich_mrr10_no_regression".to_owned(),
        json!(
            text_rich_v3["mrr10"].as_f64().unwrap_or(0.0)
                >= text_rich_v2["mrr10"].as_f64().unwrap_or(1.0)
        ),
    );
    for (lang, floor) in [("en", 0.60), ("ru", 0.55)] {
        let v2 = &languages[lang]["v2"];
        let v3 = &languages[lang]["v3"];
        checks.insert(
            format!("{lang}_p5_floor_{floor}"),
            json!(v3["p5"].as_f64().unwrap_or(0.0) >= floor),
        );
        checks.insert(
            format!("{lang}_mrr10_no_regression"),
            json!(v3["mrr10"].as_f64().unwrap_or(0.0) >= v2["mrr10"].as_f64().unwrap_or(1.0)),
        );
        checks.insert(
            format!("{lang}_p5_no_regression"),
            json!(v3["p5"].as_f64().unwrap_or(0.0) >= v2["p5"].as_f64().unwrap_or(1.0)),
        );
    }
    let degraded = &subsets["degraded"];
    let degraded_n = degraded["v3"]["n"].as_u64().unwrap_or(0);
    let degraded_mrr_ci_low = degraded["mrr10_delta"]["ci95_low"].as_f64().unwrap_or(-1.0);
    let degraded_p5_ci_low = degraded["p5_delta"]["ci95_low"].as_f64().unwrap_or(-1.0);
    checks.insert(
        "degraded_n_at_least_minimum".to_owned(),
        json!(degraded_n >= min_degraded_n),
    );
    checks.insert(
        "degraded_gain_ci_excludes_zero".to_owned(),
        json!(degraded_mrr_ci_low > 0.0 || degraded_p5_ci_low > 0.0),
    );
    checks.insert(
        "mixed_mrr10_gain_ci_excludes_zero".to_owned(),
        json!(
            subsets["mixed"]["mrr10_delta"]["ci95_low"]
                .as_f64()
                .unwrap_or(-1.0)
                > 0.0
        ),
    );
    let met = checks.values().all(|v| v.as_bool() == Some(true));
    json!({"checks": Value::Object(checks), "met": met})
}

#[test]
fn weights_v1_in_sample_and_held_out_quality_report() {
    let pack = Arc::new(WeightPack::parse(PACK).expect("pack parses"));
    let ops = LearnedOperators::from_pack(pack).expect("operators valid");
    assert_eq!(ops.pack_id(), "gorca-own-weights-v1");
    assert_eq!(ops.kind(), gorca_content::PackKind::Own);

    let fx = fixture("related_quality_multiview.json");
    let nodes = fx["nodes"].as_array().expect("nodes").clone();
    let hasher = HmacSha256;
    let sess = session();
    let policy = DefaultPrivacyPolicy;
    let mut views = Vec::with_capacity(nodes.len());
    let mut text_keys = Vec::with_capacity(nodes.len());
    let mut code_keys = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let (v, tk, ck) = encode_node(node, hasher, &sess, policy);
        views.push(v);
        text_keys.push(tk);
        code_keys.push(ck);
    }
    let projected: Vec<Option<ProjectedViewSet>> = views
        .iter()
        .map(|v| v.as_ref().and_then(|v| ops.project_viewset(v)))
        .collect();
    assert_eq!(projected.iter().filter(|p| p.is_some()).count(), 50);
    let repeated: Vec<Option<ProjectedViewSet>> = views
        .iter()
        .map(|v| v.as_ref().and_then(|v| ops.project_viewset(v)))
        .collect();
    for (a, b) in projected.iter().zip(&repeated) {
        let (Some(a), Some(b)) = (a, b) else { continue };
        assert_eq!(a.fused(), b.fused(), "projection/fusion is deterministic");
        assert_eq!(a.mask(), b.mask());
    }
    assert_eq!(
        ops.similarity_row(gorca_content::SpaceId::Fusion)
            .map(|r| r.kmax),
        Some(16)
    );

    // Two independent evaluations with exactly the Python report's query filter: train
    // clusters {0,2,4,6} are in-sample (configuration was selected on them); held-out
    // clusters {1,3,5,7} are the only gate evidence. Candidates span the whole fixture.
    let in_sample = evaluate_split(
        &ops,
        &nodes,
        &views,
        &projected,
        &text_keys,
        &code_keys,
        "in_sample",
    );
    let held_out = evaluate_split(
        &ops, &nodes, &views, &projected, &text_keys, &code_keys, "held_out",
    );
    let in_checks = split_checks(&in_sample, 10);
    let held_checks = split_checks(&held_out, 10);
    let in_sample_met = in_checks["met"].as_bool().unwrap_or(false);
    let held_structural_met = held_checks["met"].as_bool().unwrap_or(false);

    // The Python report is the authoritative held-out degraded vs no-enrichment ablation.
    let report_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/research/weights/eval_report.json"
    );
    let report: Value = serde_json::from_str(
        &std::fs::read_to_string(report_path).expect("eval_report.json readable"),
    )
    .expect("eval_report.json valid");
    let report_delta = report
        .get("heldout_degraded_mrr10_delta_vs_no_enrich")
        .cloned()
        .unwrap_or(Value::Null);
    let report_ci_low = report_delta["ci95_low"].as_f64().unwrap_or(-1.0);
    let no_enrich_gate_met = report_ci_low > 0.0;
    let held_out_checks = json!({
        "structural_checks": held_checks["checks"],
        "structural_checks_met": held_structural_met,
        "no_enrichment_degraded_mrr10_ci_low_gt_zero": no_enrich_gate_met,
        "no_enrichment_degraded_mrr10_delta": report_delta
    });
    let held_out_met = held_structural_met && no_enrich_gate_met;

    let gate = json!({
        "schema": "gorca.weights.gate.v2",
        "pack_id": ops.pack_id(),
        "pack_sha256": ops.pack_sha256_hex(),
        "evaluation_split": {
            "train_clusters": TRAIN_CLUSTERS,
            "heldout_clusters": HELDOUT_CLUSTERS,
            "query_rule": "queries filtered to split clusters; candidates span all fixture nodes, exactly as tools/research/weights/train_weights.py evaluate()",
            "note": "in_sample metrics are training-selected; held_out metrics plus the no-enrichment ablation CI are gate evidence"
        },
        "in_sample": {
            "metrics": in_sample,
            "checks": in_checks["checks"],
            "met": in_sample_met
        },
        "held_out": {
            "metrics": held_out,
            "checks": held_out_checks,
            "structural_checks_met": held_structural_met,
            "report_heldout_degraded_mrr10_delta_vs_no_enrich": report_delta,
            "no_enrich_gate_met": no_enrich_gate_met,
            "met": held_out_met
        },
        "pack_gate_qualified": held_out_met
    });
    println!(
        "GATE_W1 {}",
        serde_json::to_string(&gate).expect("gate json")
    );

    // In-sample fit checks are reported for regression only; they cannot qualify the pack.
    assert!(
        in_sample_met,
        "in-sample (training-split regression) metrics failed: {}",
        serde_json::to_string(&in_checks).unwrap_or_default()
    );
    // Held-out structural quality checks (hash-baseline deltas/floors) are unit-test invariants.
    assert!(
        held_structural_met,
        "held-out structural quality checks failed: {}",
        serde_json::to_string(&held_out_checks["structural_checks"]).unwrap_or_default()
    );
    // Keep the pass/fail decision of the held-out gate and its report ablation consistent;
    // the release gate runner enforces `pack_gate_qualified` and reports LC-G7 partial with
    // the CI when this is false. Plain `cargo test` must stay green while the fixture pack
    // remains non-qualified (no shipping/enabling claim is made by a passing test).
    assert_eq!(no_enrich_gate_met, report_ci_low > 0.0);
    assert_eq!(held_out_met, held_structural_met && no_enrich_gate_met);
    assert_eq!(
        held_out_met,
        held_out_checks["structural_checks_met"]
            .as_bool()
            .unwrap_or(false)
            && no_enrich_gate_met
    );
    assert_eq!(gate["pack_gate_qualified"], json!(held_out_met));
    if !held_out_met {
        eprintln!(
            "GATE_W1_PACK_NOT_QUALIFIED held_out_met=false pack_gate_qualified=false held_out_degraded_delta_ci=[{},{}] n={}",
            report_ci_low,
            report_delta["ci95_high"].as_f64().unwrap_or(f64::NAN),
            report_delta["n"].as_u64().unwrap_or(0)
        );
    }
}
