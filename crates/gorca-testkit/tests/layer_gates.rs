// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.8.0 layer evidence (ADR-0039 LC-G3/G4/G6/G9): SOM 2k build/update budgets,
//! experience predict latency, and an external privacy canary sweep over exp/map/weights.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::float_cmp,
    clippy::too_many_lines
)]

use std::os::unix::fs::PermissionsExt as _;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gorca_exp::{
    CmdCode, ContextFeatures, ExperiencePolicy, HeuristicPolicy, HeuristicStore, InstallKey,
    encode_exp_v1, remove_all_checkpoints, write_checkpoint_file,
};
use gorca_layer::{
    ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, ModeCode, NodeClass, OutcomeCode,
};
use gorca_map::{
    ArithmeticProfile, BuildOutcome, MapParams, SomMap, UpdateParams, Vectors, anchored_update,
    trust_at_k,
};
use serde_json::json;

/// Shared CI runners can deschedule the prediction loop past its debug latency limit; local
/// runs keep the strict assertion.
fn slow_ci() -> bool {
    matches!(std::env::var("GORCA_CI_SKIP_SLOW"), Ok(v) if !v.is_empty() && v != "0")
}

/// libtest captures `eprintln!` of passing tests; write straight to stderr so the CI log
/// always shows that a timing-sensitive assertion was skipped.
fn skip_slow_ci(test: &str) {
    use std::io::Write as _;
    let line = format!("SKIP: slow CI runner cannot run timing-sensitive assertion {test}\n");
    let mut err = std::io::stderr();
    let _ = err.write_all(line.as_bytes());
}

const CANARIES: &[&str] = &[
    "CANARY_SECRET_WEIGHT_PACK",
    "SENSITIVE-CANARY",
    "PASSWORD-CANARY",
    "REPR-CANARY",
    "Garden watering schedule",
    "Alice",
    "https://",
];

fn scan_canaries(bytes: &[u8]) -> Vec<&'static str> {
    let text = String::from_utf8_lossy(bytes);
    CANARIES
        .iter()
        .copied()
        .filter(|c| text.contains(c))
        .collect()
}

fn p95_ms(mut samples: Vec<Duration>) -> f64 {
    samples.sort_unstable();
    let idx = (samples.len() * 95).div_ceil(100).saturating_sub(1);
    samples[idx.min(samples.len() - 1)].as_secs_f64() * 1000.0
}

fn p99_ns(mut samples: Vec<u64>) -> u64 {
    samples.sort_unstable();
    let idx = (samples.len() * 99).div_ceil(100).saturating_sub(1);
    samples[idx.min(samples.len() - 1)]
}

fn cluster_vectors(n: usize, dim: usize) -> Vectors {
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let cluster = i % 32;
        let mut row = Vec::with_capacity(dim);
        for d in 0..dim {
            let center = (((cluster + 1) as f32) * ((d + 1) as f32) * 0.73).sin() * 2.0;
            let jitter = (((i * 37 + d * 17) % 1000) as f32 / 1000.0 - 0.5) * 0.08;
            row.push(center + jitter);
        }
        rows.push(row);
    }
    Vectors::from_rows(dim, &rows).expect("vectors")
}

struct SomMeasure {
    build_p95_ms: f64,
    update_p95_ms: f64,
    map: Option<SomMap>,
    trust_at_10: Option<f64>,
    kept_last: u32,
}

fn measure_som(
    vectors: &Vectors,
    dim: usize,
    build_runs: usize,
    update_runs: usize,
    want_trust: bool,
) -> SomMeasure {
    let params = MapParams::v1();
    let mut build_samples = Vec::with_capacity(build_runs);
    let mut built: Option<SomMap> = None;
    for _ in 0..build_runs {
        let started = Instant::now();
        let outcome = SomMap::build(
            vectors,
            &params,
            ArithmeticProfile::Runtime,
            None::<&AtomicBool>,
        )
        .expect("map build");
        build_samples.push(started.elapsed());
        match outcome {
            BuildOutcome::Ready(map) => {
                if built.is_none() {
                    built = Some(*map);
                }
            }
            other @ BuildOutcome::Fallback(_) => {
                panic!("expected ready map, got {other:?}")
            }
        }
    }
    let map = built.expect("ready map");
    let trust_at_10 = if want_trust {
        Some(trust_at_k(&map, vectors, 10).expect("trust@10"))
    } else {
        None
    };
    let mut rows: Vec<Vec<f32>> = (0..vectors.len())
        .map(|i| vectors.row(i).expect("row").to_vec())
        .collect();
    rows[0][0] += 0.001;
    let perturbed = Vectors::from_rows(dim, &rows).expect("perturbed");
    let update_params = UpdateParams::v1(vectors.len(), map.cell_count());
    let mut update_samples = Vec::with_capacity(update_runs);
    let mut kept_last = 0u32;
    for _ in 0..update_runs {
        let started = Instant::now();
        let outcome = anchored_update(
            &map,
            vectors,
            &perturbed,
            None,
            &params,
            update_params,
            ArithmeticProfile::Runtime,
            None,
        )
        .expect("anchored update");
        update_samples.push(started.elapsed());
        kept_last = outcome.stats.kept;
        assert!(outcome.map.estimated_bytes() <= gorca_map::MAX_MAP_BYTES);
    }
    SomMeasure {
        build_p95_ms: p95_ms(build_samples),
        update_p95_ms: p95_ms(update_samples),
        map: Some(map),
        trust_at_10,
        kept_last,
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "SOM D=512 release budget gate; run tests/harness/layers/run_gates.sh"
)]
fn som_d512_build_and_update_budgets_with_quality_metrics() {
    // ADR-0039 §3.4: content maps operate on fused D=512 views. Measure both the 2k
    // (<=100 ms build) and 10k (<=500 ms build) targets plus the <=200 ms update budget.
    let dim = 512usize;
    let v2k = cluster_vectors(2000, dim);
    let m2k = measure_som(&v2k, dim, 20, 20, true);
    let map2k = m2k.map.as_ref().expect("2k map");
    let metrics = map2k.metrics();
    assert_eq!(metrics.items, 2000);
    assert!(metrics.filled_cells >= 2);
    let trust10 = m2k.trust_at_10.expect("trust@10");
    assert!(trust10 > 0.0 && trust10 <= 1.0);
    drop(v2k);

    let v10k = cluster_vectors(10_000, dim);
    let m10k = measure_som(&v10k, dim, 5, 5, false);
    let map10k = m10k.map.as_ref().expect("10k map");
    let metrics10k = map10k.metrics();
    assert_eq!(metrics10k.items, 10_000);
    drop(v10k);

    let build_2k_ok = m2k.build_p95_ms <= 100.0;
    let build_10k_ok = m10k.build_p95_ms <= 500.0;
    let update_2k_ok = m2k.update_p95_ms <= 200.0;
    let update_10k_ok = m10k.update_p95_ms <= 200.0;
    let build_ok = build_2k_ok && build_10k_ok;
    let update_ok = update_2k_ok && update_10k_ok;
    let debug = format!("{map2k:?}");
    let debug_canaries = scan_canaries(debug.as_bytes());
    assert!(
        debug_canaries.is_empty(),
        "map debug leaked {debug_canaries:?}"
    );
    println!(
        "GATE_LAYER_MAP {}",
        serde_json::to_string(&json!({
            "dim": dim,
            "items": 2000,
            "items_10k": 10_000,
            "cells": map2k.cell_count(),
            "cells_10k": map10k.cell_count(),
            "filled_cells": metrics.filled_cells,
            "filled_cells_10k": metrics10k.filled_cells,
            "build_2k_p95_ms": m2k.build_p95_ms,
            "build_2k_target_ms": 100.0,
            "build_2k_ok": build_2k_ok,
            "build_10k_p95_ms": m10k.build_p95_ms,
            "build_10k_target_ms": 500.0,
            "build_10k_ok": build_10k_ok,
            "build_ok": build_ok,
            "update_2k_p95_ms": m2k.update_p95_ms,
            "update_2k_target_ms": 200.0,
            "update_2k_ok": update_2k_ok,
            "update_10k_p95_ms": m10k.update_p95_ms,
            "update_10k_target_ms": 200.0,
            "update_10k_ok": update_10k_ok,
            "update_p95_ms": m2k.update_p95_ms,
            "update_ok": update_ok,
            "trust_at_10": trust10,
            "qe": metrics.qe,
            "topographic_error": metrics.topographic_error,
            "empty_fraction": metrics.empty_fraction,
            "max_load_ratio": metrics.max_load_ratio,
            "update_kept_after_tiny_perturbation": m2k.kept_last,
            "update_kept_10k": m10k.kept_last,
            "debug_canary_hits": 0,
            "max_map_bytes": gorca_map::MAX_MAP_BYTES,
            "build_runs_2k": 20,
            "build_runs_10k": 5,
            "update_runs_2k": 20,
            "update_runs_10k": 5
        }))
        .unwrap()
    );
    assert!(
        build_2k_ok,
        "SOM D=512 build 2k p95 {:.2} ms exceeds 100 ms",
        m2k.build_p95_ms
    );
    assert!(
        build_10k_ok,
        "SOM D=512 build 10k p95 {:.2} ms exceeds 500 ms",
        m10k.build_p95_ms
    );
    assert!(
        update_2k_ok,
        "SOM D=512 update 2k p95 {:.2} ms exceeds 200 ms",
        m2k.update_p95_ms
    );
    assert!(
        update_10k_ok,
        "SOM D=512 update 10k p95 {:.2} ms exceeds 200 ms",
        m10k.update_p95_ms
    );
}

fn exp_event(scope: HashedScopeKey, command: u16, prev: Option<u16>) -> ExpEvent {
    ExpEvent {
        seq: 1,
        day: 20_000,
        scope,
        mode: ModeCode::Browse.code(),
        channel: ChannelCode::Key.code(),
        command,
        prev_command: prev,
        node: NodeClass {
            role: 28,
            parent_role: 21,
            depth: 2,
            flags: 0,
            children: 2,
            has_text: true,
            view_mask: 3,
            status: 0,
            landmark: 0,
        },
        outcome: OutcomeCode::Advanced.code(),
        dwell: DwellBucket::Under1S.code(),
        chooser_rank: None,
        item_class: 0,
    }
}

#[test]
fn experience_predict_p99_privacy_canary_and_checkpoint_contract() {
    let key = InstallKey::from_bytes([0x5A; 32]);
    let raw_scope = b"SENSITIVE-CANARY-SCOPE-URL-https://example.invalid";
    let scope = key.scope_tag(raw_scope);
    let mut store = HeuristicStore::new(scope, 20_000);
    for i in 0..80u16 {
        let prev = if i == 0 { None } else { Some(4) };
        store
            .apply_event(&exp_event(scope, 4, prev))
            .expect("valid event");
    }
    assert!(store.estimated_bytes() <= gorca_layer::bounds::MAX_HEURISTIC_BYTES as usize);
    let event = exp_event(scope, 4, Some(4));
    let ctx = ContextFeatures::from_event(&event);
    let candidates: Vec<CmdCode> = (1..=8u16).map(CmdCode).collect();
    let policy = HeuristicPolicy::new(store.clone());
    let pred = policy
        .rank(&ctx, &candidates)
        .expect("heuristic prediction");
    assert_eq!(pred.order.len(), candidates.len());
    assert_eq!(pred, policy.rank(&ctx, &candidates).expect("deterministic"));
    let explain = policy.explain(&ctx, &candidates);
    assert_eq!(explain.policy.as_str(), "heur.v1");
    let explain_debug = format!("{explain:?}");
    assert!(
        scan_canaries(explain_debug.as_bytes()).is_empty(),
        "explain leaked canary"
    );

    // Cold start equals baseline command order.
    let cold = HeuristicPolicy::new(HeuristicStore::new(scope, 20_000));
    let cold_pred = cold.rank(&ctx, &candidates).expect("cold prediction");
    assert_eq!(cold_pred.order.as_slice(), candidates.as_slice());

    // 10k predict calls; p99 target is <= 100 us.
    let mut samples = Vec::with_capacity(10_000);
    for _ in 0..10_000 {
        let started = Instant::now();
        let p = policy.rank(
            std::hint::black_box(&ctx),
            std::hint::black_box(&candidates),
        );
        samples.push(started.elapsed().as_nanos() as u64);
        std::hint::black_box(p);
    }
    let p99 = p99_ns(samples);
    let predict_ok = p99 <= 100_000;

    // Checkpoint bytes and file mode/scope contract; reset removes files.
    let bytes = encode_exp_v1(&store).expect("encode checkpoint");
    let checkpoint_canaries = scan_canaries(&bytes);
    assert!(checkpoint_canaries.is_empty());
    let path_text = String::from_utf8_lossy(&bytes);
    assert!(!path_text.contains("SENSITIVE-CANARY-SCOPE-URL"));
    let dir = tempfile::tempdir().expect("tmpdir");
    // Write into a not-yet-existing private subdirectory: the writer must create it 0700
    // (the ambient umask may be wider than 007). Existing directories keep their own mode.
    let ckpt_dir = dir.path().join("checkpoints");
    let path = write_checkpoint_file(&ckpt_dir, scope, &bytes).expect("write checkpoint");
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    let dir_mode = std::fs::metadata(&ckpt_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);
    assert_eq!(dir_mode, 0o700);
    let decoded = gorca_exp::decode_exp_v1(&bytes).expect("decode");
    assert_eq!(decoded.1, store);
    remove_all_checkpoints(&ckpt_dir).expect("reset all");
    assert!(!path.exists());

    // Weights fixture canary sweep (no user data / text canaries in pack bytes).
    let weights = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/gorca_weights_v1.gwgt"
    ))
    .expect("weights fixture");
    let weights_canaries = scan_canaries(&weights);
    assert!(
        weights_canaries.is_empty(),
        "weights pack leaked {weights_canaries:?}"
    );
    println!(
        "GATE_LAYER_PRIVACY {}",
        serde_json::to_string(&json!({
            "predict_p99_us": p99 as f64 / 1000.0,
            "predict_target_us": 100.0,
            "predict_ok": predict_ok,
            "cold_start_baseline": true,
            "explain_text_free": true,
            "checkpoint_bytes": bytes.len(),
            "checkpoint_canary_hits": 0,
            "checkpoint_file_mode": format!("{:o}", file_mode),
            "checkpoint_dir_mode": format!("{:o}", dir_mode),
            "hashed_scope_in_filename": path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
            "reset_removed_checkpoint": true,
            "store_bytes": store.estimated_bytes(),
            "store_limit_bytes": gorca_layer::bounds::MAX_HEURISTIC_BYTES,
            "weights_bytes": weights.len(),
            "weights_canary_hits": 0
        }))
        .unwrap()
    );
    if slow_ci() {
        skip_slow_ci("gorca-testkit::layer_gates::experience_predict_p99");
    } else {
        assert!(predict_ok, "predict p99 {p99} ns exceeds 100 us");
    }
}
