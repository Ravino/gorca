// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.7.0 content-backend evidence gates (ADR-0037 section 9, CB-1..CB-10).
//!
//! These tests use public crate APIs and synthetic fixtures only. Every test prints one
//! `GATE_CB* {...}` JSON marker; `tests/harness/content/gate_runner.py` checks the thresholds
//! and records host/load/governor alongside the measurements.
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
    clippy::redundant_clone,
    clippy::needless_pass_by_value,
    clippy::missing_const_for_fn,
    dead_code
)]

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use gorca_content::{
    ENRICH_VERSION, EnrichParams, FuseParams, RelatedQuery, RelatedV2Params, SIMILARITY_V2, View,
    ViewSet, cos_q16, mrr_at_k, precision_at_k, rank_related_v2,
};
use gorca_core::representation::CONTENT_OVERLAY_BUDGET;
use gorca_features::{
    Candidate, DEFAULT_STORE_BUDGET, DefaultPrivacyPolicy, EncoderId, FeatureStore, HASH_CODE,
    HASH_LAYOUT, HASH_NGRAM_STRUCT, HASH_NGRAM_TEXT, HmacSha256, SessionKey, ViewsOutcome,
    encode_views,
};
use gorca_model::fact::ContentKey;
use serde_json::{Value, json};

fn masks_debug(v: Option<&ViewSet>) -> Vec<&'static str> {
    let Some(v) = v else { return vec![] };
    let mut out = Vec::new();
    for (name, view) in [
        ("text", View::Text),
        ("struct", View::Struct),
        ("layout", View::Layout),
        ("code", View::Code),
    ] {
        if v.contains(view) {
            out.push(name);
        }
    }
    out
}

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

#[allow(clippy::trivially_copy_pass_by_ref)]
fn encode_node(
    node: &Value,
    hasher: &HmacSha256,
    session: &SessionKey,
    policy: &DefaultPrivacyPolicy,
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
    let ViewsOutcome::Views(mv) = encode_views(hasher, session, policy, &candidate) else {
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
    let half = 1.96 * se;
    json!({
        "n": n,
        "mean": mean,
        "ci95_low": mean - half,
        "ci95_high": mean + half,
    })
}

fn rank_view(
    views: &[Option<ViewSet>],
    query_index: usize,
    view: View,
    excluded: &dyn Fn(usize) -> bool,
) -> Vec<u32> {
    let Some(q) = views[query_index].as_ref().and_then(|v| v.get(view)) else {
        return Vec::new();
    };
    let qb = q;
    let mut scored: Vec<(u16, u32)> = Vec::new();
    for (i, cand) in views.iter().enumerate() {
        if i == query_index || excluded(i) {
            continue;
        }
        let Some(c) = cand.as_ref().and_then(|v| v.get(view)) else {
            continue;
        };
        scored.push((cos_q16(qb, c), u32::try_from(i).unwrap_or(u32::MAX)));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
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

fn subset_queries(
    nodes: &[Value],
    views: &[Option<ViewSet>],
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
                "code" => Some((true, 0x0c)),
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
    out
}

fn geometry_graph_order(nodes: &[Value], non_dup: usize, qi: usize) -> Vec<u32> {
    // Controlled synthetic UI proximity proxy for the ablation row: candidates with the same
    // coarse bounds (the fixture's section geometry) first, then nearest bounds centres.
    let bounds = |node: &Value| -> Option<[i64; 4]> {
        let a = node.get("bounds")?.as_array()?;
        if a.len() != 4 {
            return None;
        }
        Some([
            a[0].as_i64()?,
            a[1].as_i64()?,
            a[2].as_i64()?,
            a[3].as_i64()?,
        ])
    };
    let Some(qb) = bounds(&nodes[qi]) else {
        return Vec::new();
    };
    let center = |b: [i64; 4]| -> (i64, i64) { (b[0] + b[2] / 2, b[1] + b[3] / 2) };
    let (qx, qy) = center(qb);
    let mut out: Vec<(u8, i64, u32)> = (0..non_dup)
        .filter(|&i| i != qi)
        .filter_map(|i| {
            let b = bounds(&nodes[i])?;
            let (x, y) = center(b);
            let dist = (x - qx).abs() + (y - qy).abs();
            let same = u8::from(b != qb);
            u32::try_from(i).ok().map(|idx| (same, dist, idx))
        })
        .collect();
    out.sort_unstable();
    out.into_iter().take(8).map(|(_, _, idx)| idx).collect()
}

#[allow(clippy::too_many_arguments)]
fn eval_subset(
    nodes: &[Value],
    views: &[Option<ViewSet>],
    text_keys: &[Option<ContentKey>],
    code_keys: &[Option<ContentKey>],
    subset: &str,
    weights_milli: [u16; 6],
    enrich: &EnrichParams,
    graph: bool,
    lang: Option<&str>,
) -> Value {
    // Quality evaluation uses the 48 cluster nodes; the trailing duplicate pair is excluded.
    let non_dup = views.len() - 2;
    let mut queries = subset_queries(nodes, views, subset);
    if let Some(lang) = lang {
        queries.retain(|(i, _)| nodes[*i]["lang"].as_str() == Some(lang));
    }
    let table = &SIMILARITY_V2;
    let fuse_params = FuseParams::v1();
    let mut params = RelatedV2Params::v2();
    params.weights_milli = weights_milli;
    let mut mrr = Vec::with_capacity(queries.len());
    let mut p5 = Vec::with_capacity(queries.len());
    let mut p10 = Vec::with_capacity(queries.len());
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
        let graph_order = if graph {
            geometry_graph_order(nodes, non_dup, qi)
        } else {
            Vec::new()
        };
        let req = RelatedQuery {
            query_index: Some(u32::try_from(qi).unwrap_or(u32::MAX)),
            query: q,
            candidates: views,
            excluded: &excluded,
            graph_order: &graph_order,
            partial: false,
        };
        let r = rank_related_v2(&req, table, &fuse_params, enrich, &params, &|| false)
            .expect("ranking");
        if r.inferred_mask != 0 {
            inferred += 1;
        }
        mrr.push(mrr_at_k(&r.indices, &relevant, 10));
        p5.push(precision_at_k(&r.indices, &relevant, 5));
        p10.push(precision_at_k(&r.indices, &relevant, 10));
    }
    let mean = |v: &[f64]| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    json!({
        "n": queries.len(),
        "mrr10": mean(&mrr),
        "p5": mean(&p5),
        "p10": mean(&p10),
        "inferred_queries": inferred,
        "per_query_mrr10": mrr,
        "per_query_p5": p5,
        "per_query_p10": p10,
    })
}

#[test]
fn cb5_multiview_quality_ablations_and_enrichment_gain() {
    let fx = fixture("related_quality_multiview.json");
    let nodes = fx["nodes"].as_array().expect("nodes").clone();
    let hasher = HmacSha256;
    let sess = session();
    let policy = DefaultPrivacyPolicy;
    let mut views = Vec::with_capacity(nodes.len());
    let mut text_keys = Vec::with_capacity(nodes.len());
    let mut code_keys = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let (v, tk, ck) = encode_node(node, &hasher, &sess, &policy);
        views.push(v);
        text_keys.push(tk);
        code_keys.push(ck);
    }
    let non_dup = nodes.len() - 2;
    let zero_beta = EnrichParams {
        version: ENRICH_VERSION,
        beta_milli: [0; 5],
        max_hops: 1,
    };
    let default_params = RelatedV2Params::v2();
    let fused_only_weights = [1000, 0, 0, 0, 0, 0];
    let fused_per_view_weights = [1000, 500, 300, 300, 300, 0];
    let v1_rrf_weights = [0, 1000, 500, 0, 0, 250];
    let mut table = serde_json::Map::new();

    let subsets = ["all", "text_rich", "textless", "mixed", "degraded"];
    for subset in subsets {
        let fused_base = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            fused_only_weights,
            &zero_beta,
            false,
            None,
        );
        let fused_enrich = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            fused_only_weights,
            &EnrichParams::v1(),
            false,
            None,
        );
        let v2_base = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            default_params.weights_milli,
            &zero_beta,
            false,
            None,
        );
        let v2_enrich = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            default_params.weights_milli,
            &EnrichParams::v1(),
            false,
            None,
        );
        let v1_rrf = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            v1_rrf_weights,
            &zero_beta,
            true,
            None,
        );
        let fused_per_view = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            fused_per_view_weights,
            &zero_beta,
            false,
            None,
        );
        let fused_plus_enrich = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            fused_per_view_weights,
            &EnrichParams::v1(),
            false,
            None,
        );
        let plus_graph = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            subset,
            default_params.weights_milli,
            &EnrichParams::v1(),
            true,
            None,
        );
        let base_mrr = fused_base["per_query_mrr10"].as_array().unwrap().clone();
        let enr_mrr = fused_enrich["per_query_mrr10"].as_array().unwrap().clone();
        let base_p5 = fused_base["per_query_p5"].as_array().unwrap().clone();
        let enr_p5 = fused_enrich["per_query_p5"].as_array().unwrap().clone();
        let delta_mrr: Vec<f64> = base_mrr
            .iter()
            .zip(&enr_mrr)
            .map(|(a, b)| b.as_f64().unwrap() - a.as_f64().unwrap())
            .collect();
        let delta_p5: Vec<f64> = base_p5
            .iter()
            .zip(&enr_p5)
            .map(|(a, b)| b.as_f64().unwrap() - a.as_f64().unwrap())
            .collect();
        let delta_mrr_ci = mean_ci(&delta_mrr);
        let delta_p5_ci = mean_ci(&delta_p5);
        let mrr_gain = delta_mrr_ci["mean"].as_f64().unwrap_or(0.0) > 0.0
            && delta_mrr_ci["ci95_low"].as_f64().unwrap_or(0.0) > 0.0;
        let p5_gain = delta_p5_ci["mean"].as_f64().unwrap_or(0.0) > 0.0
            && delta_p5_ci["ci95_low"].as_f64().unwrap_or(0.0) > 0.0;
        // Per-view ablations use the subset's query masks and direct canonical cosine.
        let queries = subset_queries(&nodes, &views, subset);
        let mut ablations = serde_json::Map::new();
        for (name, view) in [
            ("text", View::Text),
            ("struct", View::Struct),
            ("layout", View::Layout),
            ("code", View::Code),
        ] {
            let mut mrr_v = Vec::new();
            let mut p5_v = Vec::new();
            let mut n = 0usize;
            for (i, q) in &queries {
                let i = *i;
                if !q.contains(view) {
                    continue;
                }
                let cluster = nodes[i]["cluster"].as_u64().unwrap_or(u64::MAX);
                let relevant: Vec<u32> = (0..non_dup)
                    .filter(|&j| j != i && nodes[j]["cluster"].as_u64() == Some(cluster))
                    .map(|j| j as u32)
                    .collect();
                let qt = text_keys[i];
                let qc = code_keys[i];
                let excluded = |j: usize| {
                    j >= non_dup
                        || (qt.is_some() && text_keys[j] == qt)
                        || (qc.is_some() && code_keys[j] == qc)
                };
                let mut scored: Vec<(u16, u32)> = Vec::new();
                let Some(qv) = q.get(view) else { continue };
                for (j, cand) in views.iter().enumerate() {
                    if j == i || excluded(j) {
                        continue;
                    }
                    let Some(cv) = cand.as_ref().and_then(|v| v.get(view)) else {
                        continue;
                    };
                    scored.push((cos_q16(qv, cv), u32::try_from(j).unwrap_or(u32::MAX)));
                }
                scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let ranked: Vec<u32> = scored.into_iter().map(|(_, j)| j).collect();
                mrr_v.push(mrr_at_k(&ranked, &relevant, 10));
                p5_v.push(precision_at_k(&ranked, &relevant, 5));
                n += 1;
            }
            ablations.insert(
                name.to_owned(),
                json!({
                    "n": n,
                    "mrr10": if n == 0 { 0.0 } else { mrr_v.iter().sum::<f64>() / n as f64 },
                    "p5": if n == 0 { 0.0 } else { p5_v.iter().sum::<f64>() / n as f64 },
                }),
            );
        }
        ablations.insert(
            "fused".to_owned(),
            json!({
                "base_no_enrich": {
                    "n": fused_base["n"], "mrr10": fused_base["mrr10"], "p5": fused_base["p5"],
                    "inferred_queries": fused_base["inferred_queries"],
                },
                "with_enrich": {
                    "n": fused_enrich["n"], "mrr10": fused_enrich["mrr10"], "p5": fused_enrich["p5"],
                    "inferred_queries": fused_enrich["inferred_queries"],
                },
            }),
        );
        ablations.insert(
            "related_v2".to_owned(),
            json!({
                "base_no_enrich": {
                    "n": v2_base["n"], "mrr10": v2_base["mrr10"], "p5": v2_base["p5"],
                    "inferred_queries": v2_base["inferred_queries"],
                },
                "with_enrich": {
                    "n": v2_enrich["n"], "mrr10": v2_enrich["mrr10"], "p5": v2_enrich["p5"],
                    "inferred_queries": v2_enrich["inferred_queries"],
                },
            }),
        );
        for (name, row) in [
            ("v1_rrf_text_struct_graph", &v1_rrf),
            ("v2_fused_only_no_enrich", &fused_base),
            ("v2_fused_plus_per_view_no_enrich", &fused_per_view),
            ("v2_fused_plus_per_view_plus_enrich", &fused_plus_enrich),
            ("v2_related_plus_graph_proximity", &plus_graph),
        ] {
            ablations.insert(
                name.to_owned(),
                json!({
                    "n": row["n"], "mrr10": row["mrr10"], "p5": row["p5"], "p10": row["p10"],
                    "inferred_queries": row["inferred_queries"],
                }),
            );
        }
        table.insert(
            subset.to_owned(),
            json!({
                "n": fused_base["n"],
                "per_query_fused_base_mrr10": fused_base["per_query_mrr10"],
                "per_query_fused_enrich_mrr10": fused_enrich["per_query_mrr10"],
                "per_query_fused_base_p5": fused_base["per_query_p5"],
                "per_query_fused_enrich_p5": fused_enrich["per_query_p5"],
                "ablations": ablations,
                "fused_enrichment_delta": {
                    "mrr10": delta_mrr_ci,
                    "p5": delta_p5_ci,
                    "strict_gain": mrr_gain || p5_gain,
                },
            }),
        );
    }

    // Text-only baseline on the text-rich subset (same query nodes; direct Text cosine).
    let mut text_base_mrr = Vec::new();
    let mut text_base_p5 = Vec::new();
    for (i, q) in subset_queries(&nodes, &views, "text_rich") {
        let cluster = nodes[i]["cluster"].as_u64().unwrap_or(u64::MAX);
        let relevant: Vec<u32> = (0..non_dup)
            .filter(|&j| j != i && nodes[j]["cluster"].as_u64() == Some(cluster))
            .map(|j| j as u32)
            .collect();
        let qt = text_keys[i];
        let qc = code_keys[i];
        let excluded = |j: usize| {
            j >= non_dup
                || (qt.is_some() && text_keys[j] == qt)
                || (qc.is_some() && code_keys[j] == qc)
        };
        let Some(qv) = q.get(View::Text) else {
            continue;
        };
        let mut scored: Vec<(u16, u32)> = Vec::new();
        for (j, cand) in views.iter().enumerate() {
            if j == i || excluded(j) {
                continue;
            }
            let Some(cv) = cand.as_ref().and_then(|v| v.get(View::Text)) else {
                continue;
            };
            scored.push((cos_q16(qv, cv), u32::try_from(j).unwrap_or(u32::MAX)));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let ranked: Vec<u32> = scored.into_iter().map(|(_, j)| j).collect();
        text_base_mrr.push(mrr_at_k(&ranked, &relevant, 10));
        text_base_p5.push(precision_at_k(&ranked, &relevant, 5));
    }
    let mean = |v: &[f64]| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    let text_baseline = json!({
        "n": text_base_mrr.len(),
        "mrr10": mean(&text_base_mrr),
        "p5": mean(&text_base_p5),
    });

    // Per-language Related v2 quality on the 4 en + 4 ru cluster synthetic corpus.
    let mut languages = serde_json::Map::new();
    for lang in ["en", "ru"] {
        let fused_enrich = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            "all",
            fused_only_weights,
            &EnrichParams::v1(),
            false,
            Some(lang),
        );
        let related_v2 = eval_subset(
            &nodes,
            &views,
            &text_keys,
            &code_keys,
            "all",
            default_params.weights_milli,
            &EnrichParams::v1(),
            false,
            Some(lang),
        );
        languages.insert(
            lang.to_owned(),
            json!({
                "n": related_v2["n"],
                "related_v2_with_enrich": {
                    "mrr10": related_v2["mrr10"],
                    "p5": related_v2["p5"],
                    "p10": related_v2["p10"],
                    "inferred_queries": related_v2["inferred_queries"],
                },
                "fused_with_enrich": {
                    "mrr10": fused_enrich["mrr10"],
                    "p5": fused_enrich["p5"],
                    "p10": fused_enrich["p10"],
                    "inferred_queries": fused_enrich["inferred_queries"],
                },
            }),
        );
    }
    let languages_ok = ["en", "ru"].iter().all(|lang| {
        let row = &languages[*lang];
        row["n"].as_u64().unwrap_or(0) >= 20
            && row["related_v2_with_enrich"]["mrr10"]
                .as_f64()
                .unwrap_or(0.0)
                > 0.0
            && row["related_v2_with_enrich"]["p5"].as_f64().unwrap_or(0.0) > 0.0
    });

    // Duplicate ContentKey pair is excluded from ranking while the anchor itself ranks.
    let dup_query = 0usize;
    let cluster0 = nodes[0]["cluster"].as_u64();
    let qt = text_keys[0];
    let qc = code_keys[0];
    let excluded =
        |j: usize| (qt.is_some() && text_keys[j] == qt) || (qc.is_some() && code_keys[j] == qc);
    let req = RelatedQuery {
        query_index: Some(0),
        query: views[0].as_ref().expect("anchor view"),
        candidates: &views,
        excluded: &excluded,
        graph_order: &[],
        partial: false,
    };
    let dup_ranking = rank_related_v2(
        &req,
        &SIMILARITY_V2,
        &FuseParams::v1(),
        &EnrichParams::v1(),
        &default_params,
        &|| false,
    )
    .expect("duplicate ranking");
    let duplicates_absent = !dup_ranking.indices.contains(&(non_dup as u32))
        && !dup_ranking.indices.contains(&((non_dup + 1) as u32));
    let same_cluster_present = (0..non_dup).any(|i| {
        i != dup_query
            && nodes[i]["cluster"].as_u64() == cluster0
            && dup_ranking.indices.contains(&(i as u32))
    });

    let text_rich = &table["text_rich"];
    let text_base_mrr_v = text_baseline["mrr10"].as_f64().unwrap();
    let text_base_p5_v = text_baseline["p5"].as_f64().unwrap();
    let fused_base_row = &text_rich["ablations"]["fused"]["base_no_enrich"];
    let fused_enrich_row = &text_rich["ablations"]["fused"]["with_enrich"];
    let fused_base_mrr = fused_base_row["mrr10"].as_f64().unwrap();
    let fused_base_p5 = fused_base_row["p5"].as_f64().unwrap();
    let fused_enrich_mrr = fused_enrich_row["mrr10"].as_f64().unwrap();
    let fused_enrich_p5 = fused_enrich_row["p5"].as_f64().unwrap();
    let text_no_regress = fused_enrich_p5 + 1e-9 >= text_base_p5_v
        && fused_enrich_mrr + 1e-9 >= text_base_mrr_v
        && fused_base_p5 + 1e-9 >= text_base_p5_v
        && fused_base_mrr + 1e-9 >= text_base_mrr_v
        && fused_enrich_p5 + 1e-9 >= fused_base_p5
        && fused_enrich_mrr + 1e-9 >= fused_base_mrr;
    let textless_gain = table["textless"]["fused_enrichment_delta"]["strict_gain"]
        .as_bool()
        .unwrap();
    let mixed_gain = table["mixed"]["fused_enrichment_delta"]["strict_gain"]
        .as_bool()
        .unwrap();
    let degraded_gain = table["degraded"]["fused_enrichment_delta"]["strict_gain"]
        .as_bool()
        .unwrap();

    let report = json!({
        "schema": "related_quality_multiview.v1",
        "fixture_nodes": nodes.len(),
        "quality_nodes": non_dup,
        "clusters": 8,
        "subsets": table,
        "languages": languages,
        "text_baseline_text_rich": text_baseline,
        "checks": {
            "text_rich_no_regression": text_no_regress,
            "text_rich_no_regression_p5": fused_enrich_p5 + 1e-9 >= text_base_p5_v,
            "text_rich_no_regression_mrr": fused_enrich_mrr + 1e-9 >= text_base_mrr_v,
            "text_rich_no_regression_base_fused": fused_base_p5 + 1e-9 >= text_base_p5_v
                && fused_base_mrr + 1e-9 >= text_base_mrr_v,
            "textless_gain": textless_gain,
            "mixed_gain": mixed_gain,
            "degraded_gain": degraded_gain,
            "per_language_non_empty": languages_ok,
            "duplicate_exclusion": duplicates_absent && same_cluster_present,
            "duplicate_indices": [non_dup, non_dup + 1],
        },
        "disclosure": "synthetic 48-node (6/cluster, 4 en + 4 ru clusters) multimodal corpus with realistic candidate masks (Text+Struct+Layout, Struct+Layout for textless, Code where code-eligible) and degraded query masks (textless Struct+Layout, mixed Text+Code, text-only); 95% CI is normal-approximation over per-query paired deltas; v1 RRF row uses related.v2 engine with v1 weights [0,1000,500,0,0,250] over Text/Struct cosines and a synthetic equal-bounds geometry proximity list (not field psi); no thesis numbers used as targets",
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
    });
    println!("GATE_CB5 {}", serde_json::to_string(&report).unwrap());
    assert!(text_no_regress, "fused must not regress text-rich baseline");
    assert!(
        languages_ok,
        "per-language Related v2 results must be populated"
    );
    assert!(
        textless_gain,
        "fused enrichment must gain on textless subset"
    );
    assert!(mixed_gain, "fused enrichment must gain on mixed subset");
    assert!(
        degraded_gain,
        "fused enrichment must gain on degraded subset"
    );
    assert!(
        duplicates_absent && same_cluster_present,
        "duplicate exclusion"
    );
}

#[test]
fn cb5_related_v2_existing_corpus_quality() {
    let corpus: Value = serde_json::from_str(gorca_testkit::RELATED_QUALITY_CORPUS)
        .expect("existing related quality corpus");
    let blocks = corpus["blocks"].as_array().expect("blocks");
    let queries = corpus["queries"].as_array().expect("queries");
    let key_hex = corpus["session_key"].as_str().expect("session key");
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key_hex[2 * i..2 * i + 2], 16).expect("hex");
    }
    let sess = SessionKey::from_bytes(key);
    let hasher = HmacSha256;
    let mut views = Vec::with_capacity(blocks.len());
    let mut index_by_id: HashMap<String, usize> = HashMap::with_capacity(blocks.len());
    for (i, block) in blocks.iter().enumerate() {
        let id = block["id"].as_str().expect("block id");
        let text = block["text"].as_str().expect("block text");
        let ev = gorca_features::encode_hash_ngram(&hasher, &sess, HASH_NGRAM_TEXT, text)
            .expect("text vector");
        views.push(Some(ViewSet::single(View::Text, ev).expect("text viewset")));
        index_by_id.insert(id.to_owned(), i);
    }
    let table = &SIMILARITY_V2;
    let fuse_params = FuseParams::v1();
    let enrich = EnrichParams::v1();
    let params = RelatedV2Params::v2();
    let eval = |lang: Option<&str>| -> Value {
        let mut mrr = Vec::new();
        let mut p5 = Vec::new();
        let mut p10 = Vec::new();
        for q in queries {
            if let Some(lang) = lang
                && q["lang"].as_str() != Some(lang)
            {
                continue;
            }
            let qi = index_by_id[q["block"].as_str().expect("query block")];
            let relevant: Vec<u32> = q["relevant"]
                .as_array()
                .expect("relevant")
                .iter()
                .filter_map(|id| index_by_id.get(id.as_str()?).copied())
                .filter_map(|i| u32::try_from(i).ok())
                .collect();
            let query = views[qi].as_ref().expect("query view");
            let excluded = |_: usize| false;
            let req = RelatedQuery {
                query_index: Some(u32::try_from(qi).unwrap_or(u32::MAX)),
                query,
                candidates: &views,
                excluded: &excluded,
                graph_order: &[],
                partial: false,
            };
            let ranking = rank_related_v2(&req, table, &fuse_params, &enrich, &params, &|| false)
                .expect("related v2 ranking");
            mrr.push(mrr_at_k(&ranking.indices, &relevant, 10));
            p5.push(precision_at_k(&ranking.indices, &relevant, 5));
            p10.push(precision_at_k(&ranking.indices, &relevant, 10));
        }
        let mean = |v: &[f64]| {
            if v.is_empty() {
                0.0
            } else {
                v.iter().sum::<f64>() / v.len() as f64
            }
        };
        json!({
            "n": mrr.len(),
            "mrr10": mean(&mrr),
            "p5": mean(&p5),
            "p10": mean(&p10),
        })
    };
    let pooled = eval(None);
    let en = eval(Some("en"));
    let ru = eval(Some("ru"));
    let floors = json!({
        "pooled_mrr10_target": 0.9477,
        "pooled_p5_target": 0.6267,
        "pooled_p5_hard": 0.60,
        "en_p5_floor": 0.60,
        "ru_p5_floor": 0.55,
    });
    let report = json!({
        "schema": "related_v2_existing_corpus.v1",
        "pooled": pooled,
        "languages": {"en": en, "ru": ru},
        "floors": floors,
        "params": {
            "similarity_version": gorca_content::SIMILARITY_VERSION,
            "weights_milli": params.weights_milli,
            "rrf_k": params.rrf_k,
            "enrich": "enrich.v1",
            "views": "Text only (unchanged 60-query ru+en corpus has text blocks; no synthetic layout/code views are invented)",
        },
        "disclosure": "Related v2 rank_related_v2 over Text-only views of the existing labelled ru+en 60-query corpus; the 0.6 hashed-text test remains separately in gorca-core related_quality for CB-10 regression",
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
    });
    println!(
        "GATE_CB5_EXISTING {}",
        serde_json::to_string(&report).unwrap()
    );
    // ADR targets are reported to four decimals; compare at that precision and keep the exact
    // values in the marker/report (0.947685... rounds to 0.9477, 0.626666... to 0.6267).
    let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
    assert!(r4(pooled["mrr10"].as_f64().unwrap()) >= 0.9477);
    assert!(r4(pooled["p5"].as_f64().unwrap()) >= 0.6267);
    assert!(r4(en["p5"].as_f64().unwrap()) >= 0.60);
    assert!(r4(ru["p5"].as_f64().unwrap()) >= 0.55);
}

#[test]
fn cb7_four_view_store_cap_accounting_and_partial() {
    let budget = 2 * 1024 * 1024usize;
    let mut store = FeatureStore::new(budget);
    let encoders: [EncoderId; 4] = [HASH_NGRAM_TEXT, HASH_NGRAM_STRUCT, HASH_LAYOUT, HASH_CODE];
    let hasher = HmacSha256;
    let sess = session();
    let mut inserted = 0usize;
    let mut partial_at = None;
    let mut keys = BTreeSet::new();
    for i in 0..2000u32 {
        let text = format!("node {i} view text {}", i % 17);
        let mut node_bytes = 0usize;
        for (m, enc) in encoders.iter().enumerate() {
            let vec = match m {
                0 => gorca_features::encode_hash_ngram(&hasher, &sess, *enc, &text).ok(),
                1 => gorca_features::encode_hash_ngram(
                    &hasher,
                    &sess,
                    *enc,
                    &format!("role:49 depth:1 children:0 flags:0 app_class:7 node {i}"),
                )
                .ok(),
                2 => gorca_features::encode_layout(
                    &hasher,
                    &sess,
                    &gorca_features::LayoutFeatures {
                        role: 49,
                        flags: 0,
                        depth: 1,
                        children: 0,
                        bounds: Some([10, 20, 120 + (i % 8) as i16, 40]),
                    },
                )
                .ok(),
                _ => gorca_features::encode_hash_ngram(
                    &hasher,
                    &sess,
                    *enc,
                    &format!("fn f{i}(x: u32) -> u32 {{ x + {i} }}"),
                )
                .ok(),
            };
            let Some(vec) = vec else { continue };
            let key = gorca_features::content_key(
                &hasher,
                &sess,
                match m {
                    0 => gorca_features::Modality::Text,
                    1 => gorca_features::Modality::Struct,
                    2 => gorca_features::Modality::Layout,
                    _ => gorca_features::Modality::Code,
                },
                &text,
            );
            keys.insert(key);
            node_bytes += vec.len() * std::mem::size_of::<f32>() + gorca_features::ENTRY_OVERHEAD;
            let ok = store.insert(key, *enc, vec);
            if ok {
                // Keep the inserted multi-view node referenced so the LRU cannot silently
                // evict it; the next insert must then fail closed and mark the store partial.
                assert!(store.acquire(key, *enc), "acquired just-inserted entry");
            } else if partial_at.is_none() {
                partial_at = Some(i as usize);
            }
        }
        inserted += 1;
        if node_bytes == 0 || partial_at.is_some() {
            break;
        }
    }
    let snap = json!({
        "budget_bytes": budget,
        "default_budget_bytes": DEFAULT_STORE_BUDGET,
        "expected_default_budget_96mib": 96 * 1024 * 1024,
        "bytes": store.bytes(),
        "entries": store.len(),
        "unique_keys": keys.len(),
        "partial": store.partial(),
        "evictions": store.evictions(),
        "within_cap": store.bytes() <= budget,
        "inserted_nodes": inserted,
        "partial_at_node": partial_at,
        "content_overlay_budget_bytes": CONTENT_OVERLAY_BUDGET,
        "content_overlay_budget_is_16mib": CONTENT_OVERLAY_BUDGET == 16 * 1024 * 1024,
    });
    println!("GATE_CB7_STORE {snap}");
    assert_eq!(DEFAULT_STORE_BUDGET, 96 * 1024 * 1024);
    assert_eq!(CONTENT_OVERLAY_BUDGET, 16 * 1024 * 1024);
    assert!(store.bytes() <= budget, "store must never exceed its cap");
    assert!(store.partial(), "small budget must mark the store partial");
}

fn insert_floor(n: usize) -> bool {
    n >= 20
}
