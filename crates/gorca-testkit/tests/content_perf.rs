// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.7.0 content-backend performance evidence (ADR-0037 CB-6/CB-7).
//!
//! Ignored under plain `cargo test`; `tests/harness/content/gate_runner.py` runs each test in
//! its own process in release profile with `--ignored --exact --nocapture` and records host
//! load/governor. Only public crate APIs and synthetic fixtures are used; nothing touches a
//! desktop, bus or live session.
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

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_content::{
    EnrichParams, FuseParams, SIMILARITY_V2, SemanticAltParams, SpaceId, VIEW_COUNT, View, ViewSet,
    knn_fused, semantic_alternative,
};
use gorca_core::representation::{
    DEFAULT_CONTEXT, FIELD_DEADLINE, RelatedLookup, ReprReply, RepresentationRuntime, ScopeSource,
};
use gorca_doc::web::{DocOp, DocRead, DocWriter, NodeSpec, SubtreeSpec, WebDoc, channel_from};
use gorca_features::SessionKey;
use gorca_graph::{AppStableId, GraphKeys, GraphMeta};
use gorca_model::DocId;
use gorca_model::sem::SemRole;
use gorca_represent::units::{Availability, Milli};
use serde_json::{Value, json};

fn avail() -> Availability {
    [Milli::ONE, Milli::ZERO, Milli::ZERO]
}

fn status_kib(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|v| v.trim().strip_suffix("kB"))
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        })
        .unwrap_or(0)
}

#[allow(clippy::cast_sign_loss)]
fn pct(samples_ms: &[f64], p: f64) -> f64 {
    if samples_ms.is_empty() {
        return f64::NAN;
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (p * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn summary_durations(samples: &[Duration]) -> Value {
    let ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    let mut sorted = ms.clone();
    sorted.sort_by(f64::total_cmp);
    json!({
        "n": ms.len(),
        "min_ms": sorted.first().copied().unwrap_or(0.0),
        "p50_ms": pct(&ms, 0.50),
        "p95_ms": pct(&ms, 0.95),
        "p99_ms": pct(&ms, 0.99),
        "max_ms": sorted.last().copied().unwrap_or(0.0),
        "mean_ms": if ms.is_empty() { 0.0 } else { ms.iter().sum::<f64>() / ms.len() as f64 },
    })
}

fn unit_view(mask: u8, seed: u64) -> ViewSet {
    let mut vectors: [Option<Arc<[f32]>>; VIEW_COUNT] = Default::default();
    let mut actual = 0u8;
    for view in [View::Text, View::Struct, View::Layout, View::Code] {
        if mask & view.bit() == 0 {
            continue;
        }
        let dim = view.dim();
        let mut data = vec![0.0f32; dim];
        let idx =
            usize::try_from((seed.wrapping_mul(31) + u64::from(view as u8)) % dim as u64).unwrap();
        data[idx] = 1.0;
        vectors[view.index()] = Some(data.into());
        actual |= view.bit();
    }
    ViewSet::from_unit_shared(actual, vectors).expect("unit viewset")
}

fn sparse_candidates(n: usize, masks: &[u8]) -> Vec<Option<ViewSet>> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mask = if i <= 1 { 0x0f } else { masks[i % masks.len()] };
        // Candidate 1 is the matching hit; the rest are distinct sparse unit directions so
        // the full lazy scan reads every candidate without allocating real vector payloads.
        let seed = if i <= 1 {
            0
        } else {
            u64::try_from(i).unwrap().wrapping_mul(17) + 1
        };
        out.push(Some(unit_view(mask, seed)));
    }
    out
}

#[test]
#[ignore = "CB-6 perf: run tests/harness/content/gate_runner.py"]
fn cb6_fused_scan_and_semantic_alt() {
    let mut out = serde_json::Map::new();
    out.insert(
        "profile".into(),
        json!(if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }),
    );
    let fuse = FuseParams::v1();
    let enrich = EnrichParams::v1();
    let query = unit_view(0x0f, 0);
    let mut fused_scan = serde_json::Map::new();
    for (label, n, samples_n) in [
        ("10k", 10_000usize, 50usize),
        ("100k", 100_000usize, 20usize),
    ] {
        let candidates = sparse_candidates(n, &[0x0f, 0x07, 0x06]);
        let filter = |_: usize| true;
        let cancel = || false;
        // Warm up page tables/allocator/branch paths.
        for _ in 0..3 {
            black_box(
                knn_fused(&query, &candidates, 16, 58_982, &fuse, &filter, &cancel)
                    .expect("knn warm"),
            );
        }
        let mut times = Vec::with_capacity(samples_n);
        for _ in 0..samples_n {
            let t = Instant::now();
            let hits =
                knn_fused(&query, &candidates, 16, 58_982, &fuse, &filter, &cancel).expect("knn");
            black_box(hits.len());
            times.push(t.elapsed());
        }
        let summary = summary_durations(&times);
        let p99 = summary["p99_ms"].as_f64().unwrap_or(f64::NAN);
        let limit = if n == 10_000 { 3.0 } else { 20.0 };
        fused_scan.insert(
            label.to_owned(),
            json!({
                "candidates": n,
                "summary": summary,
                "p99_ms": p99,
                "limit_ms": limit,
                "pass": p99 <= limit,
            }),
        );
    }
    out.insert("fused_lazy_scan".into(), Value::Object(fused_scan));

    let semantic_candidates = sparse_candidates(10_000, &[0x0f, 0x07, 0x06]);
    let eligible = |i: usize| i != 0;
    let phi = |i: usize| u16::try_from(1000 + i % 100).unwrap_or(0);
    let params = SemanticAltParams::v1();
    let cancel = || false;
    for _ in 0..3 {
        let _ = semantic_alternative(
            0,
            &semantic_candidates,
            &eligible,
            &phi,
            &params,
            &SIMILARITY_V2,
            &fuse,
            &enrich,
            &cancel,
        )
        .expect("semantic warm");
    }
    let mut sem_times = Vec::with_capacity(50);
    for _ in 0..50 {
        let t = Instant::now();
        let alt = semantic_alternative(
            0,
            &semantic_candidates,
            &eligible,
            &phi,
            &params,
            &SIMILARITY_V2,
            &fuse,
            &enrich,
            &cancel,
        )
        .expect("semantic alt");
        black_box(alt.is_some());
        sem_times.push(t.elapsed());
    }
    let sem_summary = summary_durations(&sem_times);
    let sem_p99 = sem_summary["p99_ms"].as_f64().unwrap_or(f64::NAN);
    out.insert(
        "semantic_alt_10k".into(),
        json!({
            "candidates": 10_000,
            "summary": sem_summary,
            "p99_ms": sem_p99,
            "limit_ms": 50.0,
            "pass": sem_p99 <= 50.0,
        }),
    );
    out.insert(
        "table_fusion".into(),
        SIMILARITY_V2
            .params(SpaceId::Fusion)
            .map_or(Value::Null, |p| {
                json!({
                    "tau_q16": p.tau_q16,
                    "kmax": p.kmax,
                    "version": SIMILARITY_V2.version,
                })
            }),
    );
    println!("GATE_CB6_SCAN {}", Value::Object(out));
}

struct DocFixture {
    _writer: DocWriter,
    read: DocRead,
    meta: GraphMeta,
}

fn related_doc(n: usize) -> DocFixture {
    let mut leaves = Vec::with_capacity(n);
    for j in 0..n {
        let topic = match j % 6 {
            0 => "garden watering schedule for summer plants and soil moisture",
            1 => "garden watering guide for summer flowers and vegetables",
            2 => "watering plants early in the morning with a garden hose",
            3 => "quantum mechanics lecture notes and problem sets",
            4 => "printer paper jam ink cartridge replacement guide",
            _ => "weather forecast rain wind temperature next week",
        };
        let text = format!("{topic} block number {j} with unique words {j}");
        leaves.push(SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text(&text),
        ));
    }
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), leaves);
    let mut doc = WebDoc::new(7);
    doc.apply(&DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .expect("insert document fixture");
    let (writer, read) = channel_from(doc);
    DocFixture {
        _writer: writer,
        read,
        meta: GraphMeta::new(AppStableId::from_name("content-perf.app"), 1, false),
    }
}

fn doc_source(fx: &DocFixture, doc: u32) -> ScopeSource {
    ScopeSource::Document(DocId(doc), fx.read.clone(), fx.meta)
}

fn build_content_once(
    fx: &DocFixture,
    doc: u32,
) -> (
    Option<Arc<gorca_core::representation::RelatedIndex>>,
    Duration,
    bool,
) {
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes([0x5a; 32]),
    );
    let mut rx = rx.expect("worker queue");
    let source = doc_source(fx, doc);
    let lookup = rt.related_lookup_or_request(source, rt.epoch(), &avail(), &DEFAULT_CONTEXT, None);
    assert!(matches!(lookup, RelatedLookup::Pending), "{lookup:?}");
    let req = rx.try_recv().expect("content build queued");
    let started = Instant::now();
    let reply = rt.run_job_now(req);
    let elapsed = started.elapsed();
    match reply {
        ReprReply::RelatedBuilt { ref index, .. } => {
            let index = Arc::clone(index);
            let ok = rt.complete(&reply);
            assert!(ok, "complete content build");
            (Some(index), elapsed, true)
        }
        _ => (None, elapsed, false),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "CB-6 perf: run tests/harness/content/gate_runner.py"]
async fn cb6_content_runtime_build_and_warm_query() {
    let mut out = serde_json::Map::new();
    out.insert(
        "profile".into(),
        json!(if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }),
    );
    let mut builds = serde_json::Map::new();
    let mut warm = serde_json::Map::new();
    for (label, n, reps, warm_samples) in [
        ("2k", 2_000usize, 5usize, 100usize),
        ("10k", 10_000usize, 3usize, 60usize),
    ] {
        let fx = related_doc(n);
        let doc = 42u32;
        let mut build_times = Vec::with_capacity(reps);
        let mut index = None;
        let mut failures = 0usize;
        for _ in 0..reps {
            let (idx, elapsed, ok) = build_content_once(&fx, doc);
            build_times.push(elapsed);
            if !ok {
                failures += 1;
            } else if index.is_none() {
                index = idx;
            }
        }
        let summary = summary_durations(&build_times);
        let p95 = summary["p95_ms"].as_f64().unwrap_or(f64::NAN);
        let limit = if n == 2_000 { 150.0 } else { 800.0 };
        builds.insert(
            label.to_owned(),
            json!({
                "nodes": n,
                "repetitions": reps,
                "failures": failures,
                "summary": summary,
                "p95_ms": p95,
                "limit_ms": limit,
                "pass": failures == 0 && p95 <= limit,
            }),
        );
        if let Some(idx) = index {
            // Find an eligible content node (prefer a layout-bearing leaf).
            let mut query = None;
            for (i, node) in idx.nodes.iter().enumerate() {
                if node.layout.is_some() && u32::try_from(i).is_ok() {
                    query = Some(i as u32);
                    if i > 0 {
                        break;
                    }
                }
            }
            let q = query.expect("eligible content node");
            for _ in 0..5 {
                black_box(idx.rank(q).indices.len());
            }
            let mut times = Vec::with_capacity(warm_samples);
            for _ in 0..warm_samples {
                let t = Instant::now();
                let ranking = idx.rank(q);
                black_box(ranking.indices.len());
                times.push(t.elapsed());
            }
            let wsum = summary_durations(&times);
            let wp99 = wsum["p99_ms"].as_f64().unwrap_or(f64::NAN);
            let counts = idx.view_counts();
            warm.insert(
                label.to_owned(),
                json!({
                    "nodes": n,
                    "query_node": q,
                    "samples": warm_samples,
                    "summary": wsum,
                    "p99_ms": wp99,
                    "limit_ms": 30.0,
                    "pass": wp99 <= 30.0,
                    "view_counts": {
                        "text": counts.text,
                        "structure": counts.structure,
                        "layout": counts.layout,
                        "code": counts.code,
                    },
                    "is_content": idx.is_content(),
                    "partial": idx.is_partial(),
                    "store_bytes": idx.store_bytes(),
                    "index_bytes": idx.bytes(),
                }),
            );
        }
    }
    out.insert("cold_content_build".into(), Value::Object(builds));
    out.insert("warm_content_query".into(), Value::Object(warm));
    let snap = {
        let (rt, _rx) = RepresentationRuntime::enabled_content_with_session(
            true,
            false,
            true,
            GraphKeys::process_keys(),
            FIELD_DEADLINE,
            SessionKey::from_bytes([0x5a; 32]),
        );
        rt.counters().snapshot()
    };
    out.insert(
        "runtime_graph_edges_expected_zero".into(),
        json!(snap.graph_edges),
    );
    out.insert(
        "process_memory_kib".into(),
        json!({
            "rss": status_kib("VmRSS:"),
            "vmhwm": status_kib("VmHWM:"),
        }),
    );
    println!("GATE_CB6_RUNTIME {}", Value::Object(out));
}
