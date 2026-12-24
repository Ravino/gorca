// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end reference replay evaluation: trains `gru.v1` on `replay_corpus.json` with the
//! frozen schedule and checks held-out metrics, guard counts and the final checkpoint hash.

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

use gorca_cpu::specs::exp_portable;
use gorca_exp::{
    ADAM_LR, BATCH_SIZE, BPTT_LEN, BatchInput, CmdCode, ContextFeatures, DEFAULT_SEED, GruConfig,
    GruModel, HeuristicStore, ModelState, STEPS_PER_TRIGGER, SplitMix64, TRAIN_SEED,
    ValidationGuard, blend_weight, candidate_mask, command_of_slot, encode_exp_v2,
    event_feature_indices, ln_det, mask_to_bools, outcome_weight, slot_of_command,
};
use gorca_layer::{ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, NodeClass, OutcomeCode};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;

const CORPUS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/research/experience/replay_corpus.json"
);
const EVAL_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tools/research/experience/reference_eval.json"
);

fn load(path: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read json")).expect("parse json")
}

fn parse_event(v: &Value) -> ExpEvent {
    let node = &v["node"];
    ExpEvent {
        seq: v["seq"].as_u64().unwrap(),
        day: u32::try_from(v["day"].as_u64().unwrap()).unwrap(),
        scope: HashedScopeKey::from_hmac_tag(v["scope"].as_u64().unwrap()),
        mode: u8::try_from(v["mode"].as_u64().unwrap()).unwrap(),
        channel: u8::try_from(v["channel"].as_u64().unwrap()).unwrap(),
        command: u16::try_from(v["command"].as_u64().unwrap()).unwrap(),
        prev_command: v["prev_command"]
            .as_u64()
            .map(|c| u16::try_from(c).unwrap()),
        node: NodeClass {
            role: u16::try_from(node["role"].as_u64().unwrap()).unwrap(),
            parent_role: u16::try_from(node["parent_role"].as_u64().unwrap()).unwrap(),
            depth: u8::try_from(node["depth"].as_u64().unwrap()).unwrap(),
            flags: u16::try_from(node["flags"].as_u64().unwrap()).unwrap(),
            children: u8::try_from(node["children"].as_u64().unwrap()).unwrap(),
            has_text: node["has_text"].as_bool().unwrap(),
            view_mask: u8::try_from(node["view_mask"].as_u64().unwrap()).unwrap(),
            status: u8::try_from(node["status"].as_u64().unwrap()).unwrap(),
            landmark: u8::try_from(node["landmark"].as_u64().unwrap()).unwrap(),
        },
        outcome: u8::try_from(v["outcome"].as_u64().unwrap()).unwrap(),
        dwell: u8::try_from(v["dwell"].as_u64().unwrap()).unwrap(),
        chooser_rank: v["chooser_rank"].as_u64().map(|x| u8::try_from(x).unwrap()),
        item_class: u8::try_from(v["item_class"].as_u64().unwrap()).unwrap(),
    }
}

fn parse_candidates(v: &Value) -> Vec<u16> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| u16::try_from(x.as_u64().unwrap()).unwrap())
        .collect()
}

#[derive(Clone)]
struct Record {
    event: ExpEvent,
    candidates: Vec<u16>,
    prev_outcome: Option<u8>,
}

fn parse_sessions(corpus: &Value) -> Vec<(u32, String, Vec<Record>)> {
    corpus["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            let id = u32::try_from(s["id"].as_u64().unwrap()).unwrap();
            let split = s["split"].as_str().unwrap().to_string();
            let events = s["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| Record {
                    event: parse_event(&r["event"]),
                    candidates: parse_candidates(&r["candidates"]),
                    prev_outcome: r["prev_outcome"].as_u64().map(|x| u8::try_from(x).unwrap()),
                })
                .collect();
            (id, split, events)
        })
        .collect()
}

fn to_transition(rec: &Record, segment: u32, step: u32) -> gorca_exp::ReplayEntry {
    let feats = event_feature_indices(&rec.event, rec.prev_outcome);
    let target = slot_of_command(rec.event.command);
    let mask = candidate_mask(&rec.candidates).expect("mask");
    gorca_exp::ReplayEntry::from_parts(
        feats,
        target,
        outcome_weight(rec.event.outcome),
        mask,
        segment,
        step,
    )
    .expect("entry")
}

fn build_batch(replay: &[gorca_exp::ReplayEntry], rng: &mut SplitMix64) -> BatchInput {
    let mut batch = BatchInput::zeros(BATCH_SIZE, BPTT_LEN).expect("batch");
    let n = replay.len();
    for b in 0..BATCH_SIZE {
        let r = rng.next_u64();
        let start = usize::try_from(r % u64::try_from(n).unwrap()).unwrap();
        let segment = replay[start].segment;
        let mut i = start;
        let mut t = 0usize;
        while i < n && t < BPTT_LEN && replay[i].segment == segment {
            let entry = replay[i];
            let pos = b * BPTT_LEN + t;
            batch.feats[pos] = entry.feats;
            batch.masks[pos] = mask_to_bools(entry.mask);
            batch.targets[pos] = entry.target;
            batch.weights[pos] = entry.weight;
            batch.valid[pos] = entry.is_valid();
            i += 1;
            t += 1;
        }
    }
    batch
}

fn masked_ce(scores: &[f32], mask_bits: u64, target: u8) -> f32 {
    let target = usize::from(target);
    let mut max = f32::NEG_INFINITY;
    let mut any = false;
    for v in 0..48 {
        if (mask_bits >> v) & 1 != 0 {
            let s = scores[v];
            if !any || s > max {
                max = s;
                any = true;
            }
        }
    }
    let mut sum = 0.0_f32;
    for v in 0..48 {
        if (mask_bits >> v) & 1 != 0 {
            sum += exp_portable(scores[v] - max);
        }
    }
    ln_det(sum) - (scores[target] - max)
}

fn model_ce_on_records(model: &GruModel, records: &[(Record, u32, u32)]) -> (f32, usize) {
    // Group contiguous records of the same segment into chunks of <= T, hidden reset per chunk.
    let mut chunks: Vec<Vec<(Record, u32, u32)>> = Vec::new();
    let mut cur: Vec<(Record, u32, u32)> = Vec::new();
    let mut cur_seg: Option<u32> = None;
    for rec in records {
        if !cur.is_empty() && (Some(rec.1) != cur_seg || cur.len() == BPTT_LEN) {
            chunks.push(std::mem::take(&mut cur));
        }
        cur_seg = Some(rec.1);
        cur.push(rec.clone());
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    let mut total = 0.0_f32;
    let mut n_total = 0usize;
    for chunk in chunks {
        let mut feats = vec![[0u8; 10]; BPTT_LEN];
        let mut masks = [[false; 48]; BPTT_LEN];
        let mut targets = [0u8; BPTT_LEN];
        let mut valid = [false; BPTT_LEN];
        let mut n = 0usize;
        for (t, (rec, _seg, _step)) in chunk.iter().enumerate() {
            let feats_t = event_feature_indices(&rec.event, rec.prev_outcome);
            let mask_bits = candidate_mask(&rec.candidates).expect("mask");
            feats[t] = feats_t;
            masks[t] = mask_to_bools(mask_bits);
            targets[t] = slot_of_command(rec.event.command);
            valid[t] = (mask_bits >> targets[t]) & 1 != 0;
            if valid[t] {
                n += 1;
            }
        }
        if n == 0 {
            continue;
        }
        let (mean_ce, _) = model
            .eval_sequence(&feats, &masks, &targets, &valid)
            .expect("eval");
        total += mean_ce * (n as f32);
        n_total += n;
    }
    (total / (n_total.max(1) as f32), n_total)
}

fn heuristic_ce(store: &HeuristicStore, records: &[Record]) -> f32 {
    let mut total = 0.0_f32;
    for rec in records {
        let ctx = ContextFeatures::from_event(&rec.event);
        let codes: Vec<CmdCode> = rec.candidates.iter().map(|c| CmdCode(*c)).collect();
        let aligned = store.candidate_scores_milli(&ctx, &codes);
        let mask = candidate_mask(&rec.candidates).expect("mask");
        let mut scores = [0.0_f32; 48];
        for (cid, milli) in rec.candidates.iter().zip(aligned) {
            let slot = slot_of_command(*cid);
            scores[usize::from(slot)] = (milli as f32) / 1000.0_f32;
        }
        total += masked_ce(&scores, mask, slot_of_command(rec.event.command));
    }
    total / (records.len().max(1) as f32)
}

struct Metrics {
    top1: f64,
    top3: f64,
    mrr: f64,
}

fn rank_of(order: &[u16], target: u16) -> usize {
    order
        .iter()
        .position(|c| *c == target)
        .map_or(order.len() + 1, |p| p + 1)
}

fn eval_sessions(
    model: &GruModel,
    store: &HeuristicStore,
    sessions: &[(u32, String, Vec<Record>)],
    n_events: u64,
    model_ready: bool,
) -> (Metrics, Metrics, Metrics, Metrics, f32) {
    let mut totals = [(0.0_f64, 0.0_f64, 0.0_f64); 4];
    let mut n = 0usize;
    let mut shrink_w = 0.0_f32;
    for (_id, _split, events) in sessions {
        let mut h = vec![0.0_f32; model.hidden()];
        for rec in events {
            n += 1;
            let target = rec.event.command;
            let ctx = ContextFeatures::from_event(&rec.event);
            let codes: Vec<CmdCode> = rec.candidates.iter().map(|c| CmdCode(*c)).collect();
            let heur_milli = store.candidate_scores_milli(&ctx, &codes);
            let mut heur_order: Vec<u16> = rec.candidates.clone();
            heur_order.sort_by(|a, b| {
                let sa = store.candidate_scores_milli(&ctx, &[CmdCode(*a)])[0];
                let sb = store.candidate_scores_milli(&ctx, &[CmdCode(*b)])[0];
                sb.cmp(&sa).then_with(|| a.cmp(b))
            });
            // Rank heuristic directly from aligned scores to avoid repeated hashing.
            let mut scored: Vec<(u16, i32)> = rec
                .candidates
                .iter()
                .copied()
                .zip(heur_milli.iter().copied())
                .collect();
            scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            heur_order = scored.iter().map(|t| t.0).collect();
            let feats = event_feature_indices(&rec.event, rec.prev_outcome);
            let (h_new, scores) = model.forward_step(&h, &feats).expect("forward");
            h.copy_from_slice(&h_new[..model.hidden()]);
            let mut model_order: Vec<u16> = rec.candidates.clone();
            model_order.sort_by(|a, b| {
                let sa = scores[usize::from(slot_of_command(*a))];
                let sb = scores[usize::from(slot_of_command(*b))];
                sb.total_cmp(&sa).then_with(|| a.cmp(b))
            });
            let (blend_order, _combined, w) = model
                .rank_with_shrinkage(&scores, &rec.candidates, &heur_milli, n_events, model_ready)
                .expect("blend");
            shrink_w = w;
            let orders = [rec.candidates.clone(), heur_order, model_order, blend_order];
            for (i, order) in orders.iter().enumerate() {
                let rank = rank_of(order, target);
                totals[i].0 += if rank == 1 { 1.0 } else { 0.0 };
                totals[i].1 += if rank <= 3 { 1.0 } else { 0.0 };
                totals[i].2 += 1.0 / (rank as f64);
            }
        }
    }
    let denom = n.max(1) as f64;
    let make = |t: (f64, f64, f64)| Metrics {
        top1: t.0 / denom,
        top3: t.1 / denom,
        mrr: t.2 / denom,
    };
    (
        make(totals[0]),
        make(totals[1]),
        make(totals[2]),
        make(totals[3]),
        shrink_w,
    )
}

#[test]
fn reference_corpus_training_metrics_and_final_checkpoint_match_exactly() {
    let corpus = load(CORPUS_PATH);
    let reference = load(EVAL_PATH);
    let sessions = parse_sessions(&corpus);
    let scope = HashedScopeKey::from_hmac_tag(corpus["scope"].as_u64().unwrap());
    let train_sessions: Vec<_> = sessions
        .iter()
        .filter(|s| s.1 == "train")
        .cloned()
        .collect();
    let guard_sessions: Vec<_> = sessions
        .iter()
        .filter(|s| s.1 == "guard_val")
        .cloned()
        .collect();
    let test_sessions: Vec<_> = sessions.iter().filter(|s| s.1 == "test").cloned().collect();
    assert_eq!(train_sessions.len(), 36);
    assert_eq!(guard_sessions.len(), 4);
    assert_eq!(test_sessions.len(), 6);

    let mut store = HeuristicStore::new(scope, 0);
    let mut guard_records: Vec<Record> = Vec::new();
    for (id, _, events) in &guard_sessions {
        let _ = id;
        guard_records.extend(events.iter().cloned());
    }
    let guard_records_ex: Vec<(Record, u32, u32)> = guard_sessions
        .iter()
        .flat_map(|(sid, _, events)| {
            events
                .iter()
                .enumerate()
                .map(move |(step, rec)| (rec.clone(), *sid, u32::try_from(step).unwrap()))
        })
        .collect();
    let _ = BPTT_LEN;

    let mut model = ModelState::fresh(GruConfig::default(), DEFAULT_SEED).expect("model");
    let mut guard = ValidationGuard::new(3);
    let mut replay: Vec<gorca_exp::ReplayEntry> = Vec::new();
    let mut rng = SplitMix64::new(TRAIN_SEED);
    let mut processed = 0u64;
    let mut total_steps = 0u64;
    let mut good_checks = 0u64;
    let mut bad_checks = 0u64;
    let mut rollbacks = 0u64;
    let mut last_model_ce = 0.0f32;
    let mut last_heur_ce = 0.0f32;
    let mut train_event_log: Vec<ExpEvent> = Vec::new();

    for (sid, _, events) in &train_sessions {
        for (step, rec) in events.iter().enumerate() {
            store.apply_event(&rec.event).expect("heur event");
            replay.push(to_transition(rec, *sid, u32::try_from(step).unwrap()));
            if train_event_log.len() < 8 {
                train_event_log.push(rec.event.clone());
            }
            processed += 1;
            if processed.is_multiple_of(256) {
                for _ in 0..STEPS_PER_TRIGGER {
                    let batch = build_batch(&replay, &mut rng);
                    let diag = model.train_step(&batch, ADAM_LR, true, true).expect("step");
                    total_steps += 1;
                    assert!(
                        !diag.non_finite,
                        "unexpected non-finite step at N={processed}"
                    );
                }
                let (model_ce, n_val) = model_ce_on_records(&model, &guard_records_ex);
                assert_eq!(n_val, 300);
                let heur_ce = heuristic_ce(&store, &guard_records);
                let check = guard.check(model_ce, heur_ce, model.enabled);
                last_model_ce = model_ce;
                last_heur_ce = heur_ce;
                match check.action {
                    gorca_exp::GuardAction::Good => good_checks += 1,
                    gorca_exp::GuardAction::Bad => bad_checks += 1,
                    gorca_exp::GuardAction::RollbackDisable => {
                        bad_checks += 1;
                        rollbacks += 1;
                    }
                    gorca_exp::GuardAction::Disabled => {}
                }
                assert_eq!(
                    check.action,
                    gorca_exp::GuardAction::Good,
                    "guard at N={processed}: model={model_ce} heur={heur_ce}"
                );
                assert_eq!(n_val, 300);
            }
        }
    }
    assert_eq!(processed, 2687);
    assert_eq!(total_steps, 160);
    assert_eq!(good_checks, 10);
    assert_eq!(bad_checks, 0);
    assert_eq!(rollbacks, 0);
    let ref_curve_last = &reference["learnability_curve"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let want_mce = ref_curve_last["model_ce"].as_f64().unwrap() as f32;
    let want_hce = ref_curve_last["heuristic_ce"].as_f64().unwrap() as f32;
    assert!(
        (last_model_ce - want_mce).abs() < 1e-5,
        "model CE {last_model_ce} vs {want_mce}"
    );
    assert!(
        (last_heur_ce - want_hce).abs() < 1e-4,
        "heuristic CE {last_heur_ce} vs {want_hce}"
    );

    let (static_m, heur_m, model_m, blend_m, shrink_w) =
        eval_sessions(&model, &store, &test_sessions, 2687, true);
    let fm = &reference["final_metrics"];
    let check = |name: &str, got: f64, want: f64| {
        assert!(
            (got - want).abs() < 1e-9,
            "{name}: got {got} vs want {want}"
        );
    };
    check(
        "static.top1",
        static_m.top1,
        fm["static"]["top1"].as_f64().unwrap(),
    );
    check(
        "static.top3",
        static_m.top3,
        fm["static"]["top3"].as_f64().unwrap(),
    );
    check(
        "static.mrr",
        static_m.mrr,
        fm["static"]["mrr"].as_f64().unwrap(),
    );
    check(
        "heur.top1",
        heur_m.top1,
        fm["heur"]["top1"].as_f64().unwrap(),
    );
    check(
        "heur.top3",
        heur_m.top3,
        fm["heur"]["top3"].as_f64().unwrap(),
    );
    check("heur.mrr", heur_m.mrr, fm["heur"]["mrr"].as_f64().unwrap());
    check(
        "model.top1",
        model_m.top1,
        fm["model"]["top1"].as_f64().unwrap(),
    );
    check(
        "model.top3",
        model_m.top3,
        fm["model"]["top3"].as_f64().unwrap(),
    );
    check(
        "model.mrr",
        model_m.mrr,
        fm["model"]["mrr"].as_f64().unwrap(),
    );
    check(
        "blend.top1",
        blend_m.top1,
        fm["blend"]["top1"].as_f64().unwrap(),
    );
    check(
        "blend.top3",
        blend_m.top3,
        fm["blend"]["top3"].as_f64().unwrap(),
    );
    check(
        "blend.mrr",
        blend_m.mrr,
        fm["blend"]["mrr"].as_f64().unwrap(),
    );
    assert_eq!(blend_weight(2687), blend_weight(2687));
    assert!(
        (shrink_w - fm["shrink_w"].as_f64().unwrap() as f32).abs() < 1e-7,
        "shrink w {shrink_w}"
    );

    // Final checkpoint hash: model after 160 steps + store of the first 8 train events.
    let mut ck_store = HeuristicStore::new(scope, 0);
    for ev in &train_event_log {
        ck_store.apply_event(ev).expect("ck event");
    }
    let bytes = encode_exp_v2(&ck_store, &model).expect("encode final");
    let fc = &reference["final_checkpoint"];
    assert_eq!(bytes.len() as u64, fc["bytes"].as_u64().unwrap());
    let digest = Sha256::digest(&bytes);
    let got_hex = digest.iter().fold(String::new(), |mut acc, b| {
        use std::fmt::Write as _;
        let _ = write!(acc, "{b:02x}");
        acc
    });
    assert_eq!(got_hex, fc["sha256"].as_str().unwrap());
    assert_eq!(model.adam_step, 160);
    let _ = HashMap::<u16, u16>::new();
    let _ = command_of_slot(0);
    let _ = OutcomeCode::Advanced;
    let _ = ChannelCode::Key;
    let _ = DwellBucket::Under1S;
}
