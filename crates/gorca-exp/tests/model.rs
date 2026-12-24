// SPDX-License-Identifier: GPL-3.0-or-later
//! Golden vectors, determinism, evaluation and predict-latency evidence for the 0.9a GRU model
//! (`tools/research/experience/test_vectors.json`, `exp.gru.v1`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::too_many_lines,
    clippy::useless_vec,
    clippy::needless_range_loop,
    clippy::similar_names,
    clippy::items_after_statements,
    clippy::too_many_arguments,
    clippy::redundant_closure_for_method_calls,
    clippy::field_reassign_with_default,
    clippy::float_cmp
)]

use std::time::Instant;

use gorca_cpu::specs::{
    dot_portable, exp_portable, matvec_portable, matvec_t_portable, sigmoid_portable,
    softmax_masked_portable, tanh_portable,
};
use gorca_exp::{
    BATCH_SIZE, BPTT_LEN, BatchInput, DEFAULT_SEED, ExpCheckpoint, GruConfig, GruModel,
    HeuristicStore, ModelState, ReplayEntry, Section, ValidationGuard, blend_weight,
    candidate_mask, encode_exp_v2, event_feature_indices, init_params, ln_det, mask_to_bools,
    slot_of_command,
};
use gorca_layer::{ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, NodeClass, OutcomeCode};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

const VECTORS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/research/experience/test_vectors.json"
);

/// Shared CI runners on 4 cores can deschedule a debug-build latency probe past its 100 us
/// budget through load alone. The workflow sets GORCA_CI_SKIP_SLOW=1; local runs stay strict.
fn slow_ci() -> bool {
    matches!(std::env::var("GORCA_CI_SKIP_SLOW"), Ok(v) if !v.is_empty() && v != "0")
}

/// libtest captures `eprintln!` of passing tests; write straight to stderr so the CI log
/// always shows that a timing-sensitive case was skipped.
fn skip_slow_ci(test: &str) {
    use std::io::Write as _;
    let line = format!("SKIP: slow CI runner cannot run timing-sensitive test {test}\n");
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("/dev/stderr") {
        let _ = f.write_all(line.as_bytes());
    } else {
        eprintln!("{line}");
    }
}

fn vectors() -> Value {
    let raw = std::fs::read_to_string(VECTORS_PATH).expect("read test_vectors.json");
    serde_json::from_str(&raw).expect("parse test_vectors.json")
}

fn bits_to_f32(bits: u64) -> f32 {
    f32::from_bits(u32::try_from(bits & 0xffff_ffff).expect("u32 bits"))
}

fn f32_bits(x: f32) -> u32 {
    x.to_bits()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn sha_f32(values: &[f32]) -> String {
    let mut hasher = Sha256::new();
    for v in values {
        hasher.update(v.to_le_bytes());
    }
    hex(&hasher.finalize())
}

fn parse_batch(input: &Value) -> BatchInput {
    let feats_json = input["features"].as_array().expect("features");
    let bsz = feats_json.len();
    let tlen = feats_json[0].as_array().expect("features[0]").len();
    let mut batch = BatchInput::zeros(bsz, tlen).expect("batch dims");
    for (b, seq) in feats_json.iter().enumerate() {
        for (t, row) in seq.as_array().expect("seq").iter().enumerate() {
            let vals = row.as_array().expect("row");
            let pos = b * tlen + t;
            for (i, v) in vals.iter().enumerate() {
                batch.feats[pos][i] = u8::try_from(v.as_u64().expect("feat")).expect("u8");
            }
            let mask =
                if let Some(bits) = input.get("mask_bits").and_then(serde_json::Value::as_u64) {
                    mask_to_bools(bits)
                } else if let Some(bits) = input
                    .get("mask_bits")
                    .and_then(|m| m.get(b))
                    .and_then(serde_json::Value::as_u64)
                {
                    mask_to_bools(bits)
                } else {
                    let m = input["masks"][b][t].as_array().expect("mask row");
                    let mut arr = [false; 48];
                    for (slot, v) in m.iter().enumerate() {
                        arr[slot] = v.as_u64().unwrap_or(0) != 0;
                    }
                    arr
                };
            batch.masks[pos] = mask;
            batch.targets[pos] =
                u8::try_from(input["targets"][b][t].as_u64().expect("target")).expect("u8");
            let w = input["weights"][b][t].as_u64().expect("weight bits");
            batch.weights[pos] = bits_to_f32(w);
            batch.valid[pos] = input["valid"][b][t].as_u64().unwrap_or(0) != 0;
        }
    }
    batch
}

fn fixture_event(
    seq: u64,
    day: u32,
    mode: u8,
    role: u16,
    depth: u8,
    command: u16,
    prev: Option<u16>,
    outcome: u8,
    dwell: u8,
) -> ExpEvent {
    ExpEvent {
        seq,
        day,
        scope: HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788),
        mode,
        channel: ChannelCode::Key.code(),
        command,
        prev_command: prev,
        node: NodeClass {
            role,
            parent_role: 36,
            depth,
            flags: 0,
            children: 2,
            has_text: true,
            view_mask: 3,
            status: 0,
            landmark: 3,
        },
        outcome,
        dwell: dwell.max(DwellBucket::Under250Ms.code()),
        chooser_rank: None,
        item_class: 0,
    }
}

#[test]
fn primitives_match_reference_bits() {
    let v = vectors();
    let elem = &v["primitives"]["elementary"];
    let inputs: Vec<f32> = elem["inputs"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(|x| bits_to_f32(x.as_u64().expect("bits")))
        .collect();
    for (i, x) in inputs.iter().enumerate() {
        assert_eq!(
            f32_bits(exp_portable(*x)),
            elem["exp"][i].as_u64().unwrap() as u32
        );
        assert_eq!(
            f32_bits(tanh_portable(*x)),
            elem["tanh"][i].as_u64().unwrap() as u32
        );
        assert_eq!(
            f32_bits(sigmoid_portable(*x)),
            elem["sigmoid"][i].as_u64().unwrap() as u32
        );
    }
    for (i, x) in elem["ln_inputs"].as_array().unwrap().iter().enumerate() {
        let x = bits_to_f32(x.as_u64().unwrap());
        assert_eq!(
            f32_bits(ln_det(x)),
            elem["ln"][i].as_u64().unwrap() as u32,
            "ln({x})"
        );
    }
    for (i, x) in elem["sqrt_inputs"].as_array().unwrap().iter().enumerate() {
        let x = bits_to_f32(x.as_u64().unwrap());
        assert_eq!(f32_bits(x.sqrt()), elem["sqrt"][i].as_u64().unwrap() as u32);
    }
    let dot = &v["primitives"]["dot"];
    let a: Vec<f32> = dot["a"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| bits_to_f32(x.as_u64().unwrap()))
        .collect();
    let b: Vec<f32> = dot["b"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| bits_to_f32(x.as_u64().unwrap()))
        .collect();
    assert_eq!(
        f32_bits(dot_portable(&a, &b)),
        dot["out"].as_u64().unwrap() as u32
    );
    let mv = &v["primitives"]["matvec"];
    let w_rows: Vec<Vec<f32>> = mv["W"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|x| bits_to_f32(x.as_u64().unwrap()))
                .collect()
        })
        .collect();
    let x_rows: Vec<Vec<f32>> = mv["X"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|x| bits_to_f32(x.as_u64().unwrap()))
                .collect()
        })
        .collect();
    let w_flat: Vec<f32> = w_rows.iter().flatten().copied().collect();
    for (bi, xrow) in x_rows.iter().enumerate() {
        let mut y = vec![0.0f32; w_rows.len()];
        matvec_portable(&w_flat, xrow, &mut y, w_rows.len(), xrow.len());
        for (i, got) in y.iter().enumerate() {
            assert_eq!(f32_bits(*got), mv["out"][bi][i].as_u64().unwrap() as u32);
        }
    }
    let mvt = &v["primitives"]["matvec_t"];
    let y_rows: Vec<Vec<f32>> = mvt["Y"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|x| bits_to_f32(x.as_u64().unwrap()))
                .collect()
        })
        .collect();
    for (bi, yrow) in y_rows.iter().enumerate() {
        let out_len = w_rows[0].len();
        let mut x = vec![0.0f32; out_len];
        matvec_t_portable(&w_flat, yrow, &mut x, w_rows.len(), out_len);
        for (i, got) in x.iter().enumerate() {
            assert_eq!(f32_bits(*got), mvt["out"][bi][i].as_u64().unwrap() as u32);
        }
    }
    let sm = &v["primitives"]["softmax_masked"];
    let mut scores: Vec<f32> = sm["scores"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| bits_to_f32(x.as_u64().unwrap()))
        .collect();
    let mask: Vec<bool> = sm["mask"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_bool().unwrap())
        .collect();
    softmax_masked_portable(&mut scores, &mask);
    for (i, got) in scores.iter().enumerate() {
        assert_eq!(f32_bits(*got), sm["out"][i].as_u64().unwrap() as u32);
    }
}

#[test]
fn init_layout_and_hashes_match_reference() {
    let v = vectors();
    let meta = &v["meta"];
    assert_eq!(meta["param_count_h32"].as_u64().unwrap() as usize, 11_036);
    assert_eq!(meta["param_count_h64"].as_u64().unwrap() as usize, 26_492);
    for hidden in [32usize, 64usize] {
        let theta = init_params(hidden, DEFAULT_SEED);
        let key = format!("init_h{hidden}_sha256");
        assert_eq!(sha_f32(&theta), meta[key].as_str().unwrap());
        let layout = GruConfig::for_hidden(u16::try_from(hidden).unwrap())
            .unwrap()
            .layout()
            .unwrap();
        let sections = meta[format!("sections_h{hidden}")].as_array().unwrap();
        assert_eq!(layout.sections.len(), sections.len());
        for (got, want) in layout.sections.iter().zip(sections) {
            assert_eq!(got.name, want["name"].as_str().unwrap());
            assert_eq!(got.rows, want["rows"].as_u64().unwrap() as usize);
            assert_eq!(got.cols, want["cols"].as_u64().unwrap() as usize);
            assert_eq!(got.offset, want["offset"].as_u64().unwrap() as usize);
            let _ = Section::size(got);
        }
    }
    let indices = meta["init_h32_sample_indices"].as_array().unwrap();
    let samples = meta["init_h32_sample_bits"].as_array().unwrap();
    let theta = init_params(32, DEFAULT_SEED);
    for (idx, bits) in indices.iter().zip(samples) {
        let i = idx.as_u64().unwrap() as usize;
        assert_eq!(f32_bits(theta[i]), bits.as_u64().unwrap() as u32);
    }
}

#[test]
fn feature_extraction_matches_reference_vectors() {
    let v = vectors();
    for item in v["feature_extraction"].as_array().unwrap() {
        let ev = &item["event"];
        let event = ExpEvent {
            seq: ev["seq"].as_u64().unwrap(),
            day: u32::try_from(ev["day"].as_u64().unwrap()).unwrap(),
            scope: HashedScopeKey::from_hmac_tag(ev["scope"].as_u64().unwrap()),
            mode: u8::try_from(ev["mode"].as_u64().unwrap()).unwrap(),
            channel: u8::try_from(ev["channel"].as_u64().unwrap()).unwrap(),
            command: u16::try_from(ev["command"].as_u64().unwrap()).unwrap(),
            prev_command: ev["prev_command"]
                .as_u64()
                .map(|c| u16::try_from(c).unwrap()),
            node: NodeClass {
                role: u16::try_from(ev["node"]["role"].as_u64().unwrap()).unwrap(),
                parent_role: u16::try_from(ev["node"]["parent_role"].as_u64().unwrap()).unwrap(),
                depth: u8::try_from(ev["node"]["depth"].as_u64().unwrap()).unwrap(),
                flags: u16::try_from(ev["node"]["flags"].as_u64().unwrap()).unwrap(),
                children: u8::try_from(ev["node"]["children"].as_u64().unwrap()).unwrap(),
                has_text: ev["node"]["has_text"].as_bool().unwrap(),
                view_mask: u8::try_from(ev["node"]["view_mask"].as_u64().unwrap()).unwrap(),
                status: u8::try_from(ev["node"]["status"].as_u64().unwrap()).unwrap(),
                landmark: u8::try_from(ev["node"]["landmark"].as_u64().unwrap()).unwrap(),
            },
            outcome: u8::try_from(ev["outcome"].as_u64().unwrap()).unwrap(),
            dwell: u8::try_from(ev["dwell"].as_u64().unwrap()).unwrap(),
            chooser_rank: ev["chooser_rank"]
                .as_u64()
                .map(|x| u8::try_from(x).unwrap()),
            item_class: u8::try_from(ev["item_class"].as_u64().unwrap()).unwrap(),
        };
        let prev_outcome = item["prev_outcome"]
            .as_u64()
            .map(|x| u8::try_from(x).unwrap());
        let got = event_feature_indices(&event, prev_outcome);
        let want: Vec<u8> = item["feature_indices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| u8::try_from(x.as_u64().unwrap()).unwrap())
            .collect();
        assert_eq!(&got[..], &want[..]);
    }
    let meta = &v["meta"];
    let vocab = meta["vocab"].as_array().unwrap();
    for entry in vocab {
        let slot = u8::try_from(entry["slot"].as_u64().unwrap()).unwrap();
        let command = u16::try_from(entry["command_id"].as_u64().unwrap()).unwrap();
        assert_eq!(gorca_exp::command_of_slot(slot), command);
        if slot != 0 {
            assert_eq!(slot_of_command(command), slot);
        }
    }
    let mask = candidate_mask(&[
        105, 106, 117, 118, 145, 146, 147, 148, 161, 162, 163, 164, 137, 143, 149, 101,
    ])
    .unwrap();
    assert_eq!(mask, meta["browse_habit_mask_bits"].as_u64().unwrap());
}

#[test]
fn forward_matches_reference_bits() {
    let v = vectors();
    let model = GruModel::new(GruConfig::default(), DEFAULT_SEED).expect("model");
    let batch = parse_batch(&v["forward"]["input"]);
    assert_eq!(batch.batch, 1);
    assert_eq!(batch.horizon, 3);
    let details = model.forward_batch_details(&batch).expect("forward");
    let expected = &v["forward"]["expected"];
    for (t, want) in expected["h"].as_array().unwrap().iter().enumerate() {
        let want_row = want[0].as_array().unwrap();
        for (k, w) in want_row.iter().enumerate() {
            let got = details.h[t * 32 + k];
            assert_eq!(f32_bits(got), w.as_u64().unwrap() as u32, "h t={t} k={k}");
        }
    }
    for t in 0..3 {
        for slot in 0..48 {
            let got = details.scores[t * 48 + slot];
            let want = expected["scores"][t][0][slot].as_u64().unwrap() as u32;
            assert_eq!(f32_bits(got), want, "score t={t} slot={slot}");
            let gotp = details.probs[t * 48 + slot];
            let wantp = expected["probs"][t][0][slot].as_u64().unwrap() as u32;
            assert_eq!(f32_bits(gotp), wantp, "prob t={t} slot={slot}");
        }
    }
    for t in 0..3 {
        let want = expected["ce"][0][t].as_u64().unwrap() as u32;
        assert_eq!(f32_bits(details.ce[t]), want, "ce t={t}");
    }
    assert_eq!(
        f32_bits(details.loss),
        expected["loss"].as_u64().unwrap() as u32
    );
    assert_eq!(
        details.n_valid,
        expected["n_valid"].as_u64().unwrap() as usize
    );
}

#[test]
fn backward_clip_and_adam_match_reference_bits() {
    let v = vectors();
    let batch = parse_batch(&v["backward_adam"]["input"]);
    let expected = &v["backward_adam"]["expected"];
    let mut raw_model = GruModel::new(GruConfig::default(), DEFAULT_SEED).expect("model");
    let raw = raw_model
        .train_step(&batch, 0.01, false, false)
        .expect("raw");
    let grad_raw = raw.grad.as_ref().expect("raw grad");
    assert_eq!(
        f32_bits(raw.loss),
        expected["loss"].as_u64().unwrap() as u32
    );
    for t in 0..batch.horizon {
        for b in 0..batch.batch {
            let pos = b * batch.horizon + t;
            assert_eq!(
                f32_bits(raw.ce[pos]),
                expected["ce"][b][t].as_u64().unwrap() as u32
            );
        }
    }
    assert_eq!(raw.n_valid as u64, expected["n_valid"].as_u64().unwrap());
    assert_eq!(
        sha_f32(grad_raw),
        expected["grad_raw_sha256"].as_str().unwrap()
    );
    let norm_sq = dot_portable(grad_raw, grad_raw);
    assert_eq!(
        f32_bits(norm_sq),
        expected["grad_raw_norm_sq_bits"].as_u64().unwrap() as u32
    );

    let mut model = GruModel::new(GruConfig::default(), DEFAULT_SEED).expect("model");
    let diag = model.train_step(&batch, 0.01, true, true).expect("step");
    let grad_clipped = diag.grad.as_ref().expect("clipped grad");
    assert_eq!(
        sha_f32(grad_clipped),
        expected["grad_clipped_sha256"].as_str().unwrap()
    );
    assert_eq!(
        f32_bits(diag.grad_norm),
        expected["grad_norm_bits"].as_u64().unwrap() as u32
    );
    assert!(diag.updated);
    assert_eq!(model.adam_step, expected["adam_step"].as_u64().unwrap());
    assert_eq!(
        f32_bits(model.b1_pow),
        expected["b1_pow_bits"].as_u64().unwrap() as u32
    );
    assert_eq!(
        f32_bits(model.b2_pow),
        expected["b2_pow_bits"].as_u64().unwrap() as u32
    );
    assert_eq!(
        sha_f32(&model.params),
        expected["theta_sha256"].as_str().unwrap()
    );
    assert_eq!(
        sha_f32(&model.adam_m),
        expected["m_sha256"].as_str().unwrap()
    );
    assert_eq!(
        sha_f32(&model.adam_v),
        expected["v_sha256"].as_str().unwrap()
    );
    let indices = expected["grad_selected_indices"].as_array().unwrap();
    for (pos, idx) in indices.iter().enumerate() {
        let i = idx.as_u64().unwrap() as usize;
        assert_eq!(
            f32_bits(grad_clipped[i]),
            expected["grad_clipped_selected"][pos].as_u64().unwrap() as u32
        );
        assert_eq!(
            f32_bits(model.params[i]),
            expected["theta_selected"][pos].as_u64().unwrap() as u32
        );
        assert_eq!(
            f32_bits(model.adam_m[i]),
            expected["m_selected"][pos].as_u64().unwrap() as u32
        );
        assert_eq!(
            f32_bits(model.adam_v[i]),
            expected["v_selected"][pos].as_u64().unwrap() as u32
        );
    }
    // Fixture explicitly exercises clipping.
    assert!(norm_sq > 1.0);
    let _ = (BATCH_SIZE, BPTT_LEN);
}

#[test]
fn explain_shrinkage_and_guard_match_reference_vectors() {
    let v = vectors();
    let model = GruModel::new(GruConfig::default(), DEFAULT_SEED).expect("model");
    let ex = &v["explain"];
    let h_prev: Vec<f32> = ex["h_prev"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| bits_to_f32(x.as_u64().unwrap()))
        .collect();
    let mut feats = [0u8; 10];
    for (i, x) in ex["features"].as_array().unwrap().iter().enumerate() {
        feats[i] = u8::try_from(x.as_u64().unwrap()).unwrap();
    }
    let slot = u8::try_from(ex["chosen_slot"].as_u64().unwrap()).unwrap();
    let raw = model
        .explain_chosen(&h_prev, feats, slot, 2, 4)
        .expect("explain");
    assert_eq!(
        raw.chosen_command,
        u16::try_from(ex["chosen_command"].as_u64().unwrap()).unwrap()
    );
    assert_eq!(
        f32_bits(raw.score),
        ex["score_bits"].as_u64().unwrap() as u32
    );
    assert_eq!(f32_bits(raw.bias), ex["bias_bits"].as_u64().unwrap() as u32);
    for (got, want) in raw
        .top_fields
        .iter()
        .zip(ex["top_fields"].as_array().unwrap())
    {
        assert_eq!(got.field_id as u64, want["field_id"].as_u64().unwrap());
        assert_eq!(got.field, want["field"].as_str().unwrap());
        assert_eq!(
            u64::from(got.feature_code),
            want["feature_code"].as_u64().unwrap()
        );
        assert_eq!(
            f32_bits(got.score_delta),
            want["score_delta_bits"].as_u64().unwrap() as u32
        );
    }
    for (got, want) in raw
        .top_hidden
        .iter()
        .zip(ex["top_hidden"].as_array().unwrap())
    {
        assert_eq!(got.dim as u64, want["dim"].as_u64().unwrap());
        assert_eq!(f32_bits(got.h), want["h_bits"].as_u64().unwrap() as u32);
        assert_eq!(
            f32_bits(got.head_weight),
            want["head_weight_bits"].as_u64().unwrap() as u32
        );
        assert_eq!(
            f32_bits(got.contribution),
            want["contribution_bits"].as_u64().unwrap() as u32
        );
    }

    let sh = &v["shrinkage"];
    for w in sh["weights"].as_array().unwrap() {
        let n = w["n"].as_u64().unwrap();
        assert_eq!(
            f32_bits(blend_weight(n)),
            w["w_bits"].as_u64().unwrap() as u32
        );
    }
    let mut scores = [0.0f32; 48];
    for (i, x) in sh["model_scores"].as_array().unwrap().iter().enumerate() {
        scores[i] = bits_to_f32(x.as_u64().unwrap());
    }
    let cands: Vec<u16> = sh["candidate_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| u16::try_from(x.as_u64().unwrap()).unwrap())
        .collect();
    let heuristic: Vec<i32> = sh["heuristic_milli"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| i32::try_from(x.as_i64().unwrap()).unwrap())
        .collect();
    for example in sh["examples"].as_array().unwrap() {
        let n = example["n"].as_u64().unwrap();
        let ready = example["model_ready"].as_bool().unwrap();
        let (order, combined, w) = model
            .rank_with_shrinkage(&scores, &cands, &heuristic, n, ready)
            .expect("rank");
        let want_order: Vec<u16> = example["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| u16::try_from(x.as_u64().unwrap()).unwrap())
            .collect();
        assert_eq!(order, want_order, "n={n} ready={ready}");
        assert_eq!(f32_bits(w), example["w_bits"].as_u64().unwrap() as u32);
        for (i, v) in combined.iter().enumerate() {
            assert_eq!(
                f32_bits(*v),
                example["combined_bits"][i].as_u64().unwrap() as u32
            );
        }
    }
    assert!(sh["cold_start_equals_heuristic"].as_bool().unwrap());

    let guard_vec = &v["guard"];
    let mut guard = ValidationGuard::new(3);
    let mut enabled = true;
    for step in guard_vec["rollback_sequence"].as_array().unwrap() {
        let res = guard.check(
            step["model_ce"].as_f64().unwrap() as f32,
            step["heur_ce"].as_f64().unwrap() as f32,
            enabled,
        );
        enabled = res.enabled;
        assert_eq!(res.good, step["good"].as_bool().unwrap());
        assert_eq!(u64::from(res.bad), step["bad"].as_u64().unwrap());
        assert_eq!(res.enabled, step["enabled"].as_bool().unwrap());
        assert_eq!(res.rolled_back, step["rolled_back"].as_bool().unwrap());
        let want_action = step["action"].as_str().unwrap();
        let got_action = match res.action {
            gorca_exp::GuardAction::Good => "good",
            gorca_exp::GuardAction::Bad => "bad",
            gorca_exp::GuardAction::RollbackDisable => "rollback_disable",
            gorca_exp::GuardAction::Disabled => "disabled",
        };
        assert_eq!(got_action, want_action);
    }
    let mut guard = ValidationGuard::new(3);
    let mut enabled = true;
    let reset_ce = [
        (1.0_f32, 2.0_f32),
        (3.0, 2.0),
        (3.0, 2.0),
        (1.0, 2.0),
        (3.0, 2.0),
        (3.0, 2.0),
    ];
    for (step, (mce, hce)) in guard_vec["reset_sequence"]
        .as_array()
        .unwrap()
        .iter()
        .zip(reset_ce)
    {
        let res = guard.check(mce, hce, enabled);
        enabled = res.enabled;
        assert_eq!(res.good, step["good"].as_bool().unwrap());
        assert_eq!(u64::from(res.bad), step["bad"].as_u64().unwrap());
        assert_eq!(res.rolled_back, step["rolled_back"].as_bool().unwrap());
        assert_eq!(res.enabled, step["enabled"].as_bool().unwrap());
    }
}

fn fixture_store() -> HeuristicStore {
    let scope = HashedScopeKey::from_hmac_tag(0x1122_3344_5566_7788);
    let mut store = HeuristicStore::new(scope, 0);
    for ev in [
        fixture_event(
            1,
            19_000,
            1,
            28,
            28,
            117,
            None,
            OutcomeCode::Advanced.code(),
            1,
        ),
        fixture_event(
            2,
            19_000,
            1,
            29,
            29,
            163,
            Some(117),
            OutcomeCode::Advanced.code(),
            0,
        ),
        fixture_event(
            3,
            19_001,
            0,
            81,
            31,
            89,
            None,
            OutcomeCode::Advanced.code(),
            1,
        ),
    ] {
        store.apply_event(&ev).expect("event");
    }
    store
}

#[test]
fn checkpoint_bytes_match_reference_hashes() {
    let v = vectors();
    let batch = parse_batch(&v["backward_adam"]["input"]);
    let mut state = GruModel::new(GruConfig::default(), DEFAULT_SEED).expect("model");
    let _ = state.train_step(&batch, 0.01, true, true).expect("step");
    let store = fixture_store();
    let bytes = encode_exp_v2(&store, &state).expect("encode");
    let want = &v["checkpoint"]["h32_after_adam"];
    assert_eq!(bytes.len() as u64, want["total_bytes"].as_u64().unwrap());
    assert_eq!(
        hex(&bytes[..80]),
        want["header_bytes_hex"].as_str().unwrap()
    );
    assert_eq!(
        hex(&gorca_exp::checkpoint_hash(&bytes)),
        want["sha256"].as_str().unwrap()
    );
    let (meta, decoded_store, decoded) = gorca_exp::decode_exp_v2(&bytes).expect("decode");
    assert_eq!(decoded.params.len(), 11_036);
    assert_eq!(decoded_store.total_events(), 3);
    assert_eq!(meta.model.as_ref().unwrap().adam_step, 1);
    assert_eq!(
        sha_f32(&decoded.params),
        want["weights_sha256"].as_str().unwrap()
    );
    let mut moments = decoded.adam_m.clone();
    moments.extend_from_slice(&decoded.adam_v);
    assert_eq!(sha_f32(&moments), want["moments_sha256"].as_str().unwrap());
    assert_eq!(decoded.adam_step, 1);
    assert_eq!(decoded.b1_pow.to_bits(), 0.9f32.to_bits());
    let again = encode_exp_v2(&decoded_store, &decoded).expect("re-encode");
    assert_eq!(again, bytes, "canonical roundtrip");

    let cfg64 = GruConfig::for_hidden(64).expect("h64");
    let state64 = ModelState::fresh(cfg64, DEFAULT_SEED).expect("h64 state");
    let store64 = HeuristicStore::new(HashedScopeKey::from_hmac_tag(0x0102_0304_0506_0708), 0);
    let bytes64 = encode_exp_v2(&store64, &state64).expect("encode64");
    let want64 = &v["checkpoint"]["h64_init_empty"];
    assert_eq!(
        bytes64.len() as u64,
        want64["total_bytes"].as_u64().unwrap()
    );
    assert_eq!(
        hex(&bytes64[..80]),
        want64["header_bytes_hex"].as_str().unwrap()
    );
    assert_eq!(
        hex(&gorca_exp::checkpoint_hash(&bytes64)),
        want64["sha256"].as_str().unwrap()
    );
    assert_eq!(
        sha_f32(&state64.params),
        want64["weights_sha256"].as_str().unwrap()
    );
    assert!(matches!(
        gorca_exp::decode_exp_any(&bytes64).expect("any"),
        ExpCheckpoint::V2 { .. }
    ));
}

#[test]
fn predict_latency_stays_within_budget_in_debug() {
    if slow_ci() {
        skip_slow_ci("gorca-exp::model::predict_latency_stays_within_budget_in_debug");
        return;
    }
    let model = GruModel::new(GruConfig::default(), DEFAULT_SEED).expect("model");
    let feats = [1u8, 28, 2, 23, 0, 0, 3, 0, 1, 0];
    // Warm up.
    for _ in 0..100 {
        let _ = model.forward_zero(&feats).expect("forward");
    }
    let mut samples = Vec::with_capacity(10_000);
    for _ in 0..10_000 {
        let start = Instant::now();
        let scores = model.forward_zero(&feats).expect("forward");
        let elapsed = start.elapsed();
        std::hint::black_box(scores);
        samples.push(elapsed.as_nanos() as u64);
    }
    samples.sort_unstable();
    let p99 = samples[samples.len() * 99 / 100];
    eprintln!("predict h32 p99 = {:.3} us", p99 as f64 / 1000.0);
    assert!(p99 <= 100_000, "predict p99 {p99} ns exceeds 100 us");
    let _: Option<ReplayEntry> = None;
    let _ = slot_of_command(117);
    let _ = BATCH_SIZE + BPTT_LEN;
}
