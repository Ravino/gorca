// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic offline replay evaluation harness (ADR-0039 §4.3, LC-G5).
//!
//! Given text-free replay entries and a fixed-vocabulary scoring function (model, heuristic,
//! static prior), computes next-command top-1/top-3 accuracy, MRR and masked log-loss, plus a
//! deterministic paired SplitMix64 bootstrap confidence interval.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use gorca_layer::HashedScopeKey;
use smallvec::SmallVec;

use crate::context::ContextFeatures;
use crate::features::{MAX_CANDIDATES, MODEL_VOCAB, command_of_slot, mask_slots};
use crate::heuristics::HeuristicStore;
use crate::model::{GruModel, SplitMix64};
use crate::train::{ReplayEntry, masked_logit_ce};
use crate::types::CmdCode;

/// Evaluation metrics over a set of replay transitions.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ReplayMetrics {
    /// Number of evaluated entries.
    pub n: usize,
    /// Top-1 next-command accuracy.
    pub top1: f32,
    /// Top-3 next-command accuracy.
    pub top3: f32,
    /// Mean reciprocal rank.
    pub mrr: f32,
    /// Mean masked cross-entropy.
    pub log_loss: f32,
}

/// Per-entry evaluation outcome (used for paired bootstrap differences).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EntryScore {
    /// Entry had a valid masked target.
    pub valid: bool,
    /// Top-1 indicator (1.0 or 0.0).
    pub top1: f32,
    /// Top-3 indicator (1.0 or 0.0).
    pub top3: f32,
    /// Reciprocal rank.
    pub rr: f32,
    /// Cross-entropy.
    pub ce: f32,
}

/// Evaluate one entry given 48 fixed-vocabulary scores.
#[must_use]
pub fn score_entry(entry: &ReplayEntry, scores: &[f32; MODEL_VOCAB]) -> EntryScore {
    let invalid = EntryScore {
        valid: false,
        top1: 0.0,
        top3: 0.0,
        rr: 0.0,
        ce: f32::NAN,
    };
    if !entry.is_valid() || mask_slots(entry.mask).len() > MAX_CANDIDATES {
        return invalid;
    }
    let target_slot = entry.target;
    let mut order: SmallVec<[(u8, f32); 16]> = SmallVec::new();
    for slot in mask_slots(entry.mask) {
        order.push((slot, scores[usize::from(slot)]));
    }
    order.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| command_of_slot(a.0).cmp(&command_of_slot(b.0)))
    });
    let rank = order
        .iter()
        .position(|(slot, _)| *slot == target_slot)
        .map_or(order.len() + 1, |pos| pos + 1);
    let ce = masked_logit_ce(scores, entry.mask, target_slot);
    if !ce.is_finite() {
        return invalid;
    }
    EntryScore {
        valid: true,
        top1: if rank == 1 { 1.0 } else { 0.0 },
        top3: if rank <= 3 { 1.0 } else { 0.0 },
        rr: 1.0 / rank as f32,
        ce,
    }
}

/// Evaluate a scoring function returning 48-slot scores for each entry.
pub fn evaluate_with<F>(entries: &[ReplayEntry], score: &mut F) -> ReplayMetrics
where
    F: FnMut(&ReplayEntry) -> Option<[f32; MODEL_VOCAB]>,
{
    evaluate_entries_with(entries, score).0
}

/// Evaluate and return both aggregate metrics and per-entry outcomes.
pub fn evaluate_entries_with<F>(
    entries: &[ReplayEntry],
    score: &mut F,
) -> (ReplayMetrics, Vec<EntryScore>)
where
    F: FnMut(&ReplayEntry) -> Option<[f32; MODEL_VOCAB]>,
{
    let mut outcomes = Vec::with_capacity(entries.len());
    let mut n = 0usize;
    let mut top1 = 0.0f32;
    let mut top3 = 0.0f32;
    let mut mrr = 0.0f32;
    let mut loss = 0.0f32;
    for entry in entries {
        let outcome = score(entry).map_or(
            EntryScore {
                valid: false,
                top1: 0.0,
                top3: 0.0,
                rr: 0.0,
                ce: f32::NAN,
            },
            |scores| score_entry(entry, &scores),
        );
        if outcome.valid {
            n += 1;
            top1 += outcome.top1;
            top3 += outcome.top3;
            mrr += outcome.rr;
            loss += outcome.ce;
        }
        outcomes.push(outcome);
    }
    let denom = n.max(1) as f32;
    (
        ReplayMetrics {
            n,
            top1: top1 / denom,
            top3: top3 / denom,
            mrr: mrr / denom,
            log_loss: loss / denom,
        },
        outcomes,
    )
}

/// Evaluate the raw GRU model (one forward pass from zero hidden per entry).
#[must_use]
pub fn evaluate_model(model: &GruModel, entries: &[ReplayEntry]) -> ReplayMetrics {
    evaluate_with(entries, &mut |entry| model.forward_zero(&entry.feats).ok())
}

fn prior_scores(entry: &ReplayEntry) -> [f32; MODEL_VOCAB] {
    let mut scores = [0.0_f32; MODEL_VOCAB];
    for (index, slot) in mask_slots(entry.mask).iter().enumerate() {
        let prior = (crate::heuristics::PRIOR_MILLI
            - crate::heuristics::PRIOR_STEP_MILLI * i32::try_from(index).unwrap_or(0))
        .max(0);
        scores[usize::from(*slot)] = (prior as f32) / 1000.0_f32;
    }
    scores
}

/// Evaluate the static prior (baseline order over masked slots ascending).
#[must_use]
pub fn evaluate_prior(entries: &[ReplayEntry]) -> ReplayMetrics {
    evaluate_with(entries, &mut |entry| Some(prior_scores(entry)))
}

/// Reconstruct the coarse heuristic context from an entry's feature rows (validation seam).
#[must_use]
pub fn context_from_entry(entry: &ReplayEntry) -> ContextFeatures {
    let raw_role = u16::from(entry.feats[1]);
    ContextFeatures {
        mode: entry.feats[0],
        role_bucket: u8::try_from(raw_role.min(255) >> 4).unwrap_or(15),
        depth_bucket: entry.feats[2],
        role: raw_role,
        depth: entry.feats[2] * 4,
        prev_command: Some(CmdCode(command_of_slot(entry.feats[3]))),
        prev_outcome: Some(entry.feats[4]).filter(|c| *c < 7),
        status: entry.feats[5],
        landmark: entry.feats[6],
        channel: entry.feats[7],
        dwell: entry.feats[8],
        item_class: entry.feats[9],
        day: 0,
        scope: HashedScopeKey::from_hmac_tag(0),
    }
}

/// Evaluate the deterministic heuristic store on mask slots ascending.
#[must_use]
pub fn evaluate_heuristic(store: &HeuristicStore, entries: &[ReplayEntry]) -> ReplayMetrics {
    evaluate_with(entries, &mut |entry| {
        let slots = mask_slots(entry.mask);
        let cands: SmallVec<[CmdCode; 16]> =
            slots.iter().map(|s| CmdCode(command_of_slot(*s))).collect();
        let ctx = context_from_entry(entry);
        let aligned = store.candidate_scores_milli(&ctx, &cands);
        let mut scores = [0.0_f32; MODEL_VOCAB];
        for (slot, milli) in slots.iter().zip(aligned) {
            scores[usize::from(*slot)] = (milli as f32) / 1000.0_f32;
        }
        Some(scores)
    })
}

/// Deterministic paired bootstrap 95 % confidence interval for mean difference.
/// Returns `None` when slices differ in length or are empty.
#[must_use]
pub fn bootstrap_delta_ci(
    model: &[f32],
    baseline: &[f32],
    iterations: usize,
    seed: u64,
) -> Option<[f32; 2]> {
    let n = model.len();
    if n == 0 || n != baseline.len() || iterations == 0 {
        return None;
    }
    let deltas: Vec<f32> = model.iter().zip(baseline).map(|(m, b)| m - b).collect();
    let mut rng = SplitMix64::new(seed);
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let mut sum = 0.0f32;
        for _ in 0..n {
            let idx = (rng.next_u64() % u64::try_from(n).unwrap_or(1)) as usize;
            sum += deltas[idx];
        }
        samples.push(sum / n as f32);
    }
    samples.sort_by(f32::total_cmp);
    let lo_idx = (iterations as f32 * 0.025).floor() as usize;
    let hi_idx = ((iterations as f32 * 0.975).ceil() as usize).min(iterations - 1);
    Some([samples[lo_idx], samples[hi_idx]])
}

/// Per-entry top-1 indicator vectors for model and static prior over evaluable entries only.
/// Invalid entries are dropped so paired bootstrap deltas never count them as zero deltas.
#[must_use]
pub fn top1_vectors(entries: &[ReplayEntry], model: &GruModel) -> (Vec<f32>, Vec<f32>) {
    let valid: Vec<ReplayEntry> = entries
        .iter()
        .copied()
        .filter(|entry| entry.is_valid() && mask_slots(entry.mask).len() <= MAX_CANDIDATES)
        .collect();
    let (_, m) = evaluate_entries_with(&valid, &mut |entry| model.forward_zero(&entry.feats).ok());
    let (_, b) = evaluate_entries_with(&valid, &mut |entry| Some(prior_scores(entry)));
    (
        m.into_iter().map(|e| e.top1).collect(),
        b.into_iter().map(|e| e.top1).collect(),
    )
}

/// Decode a command list for tests/replay construction.
#[must_use]
pub fn command_candidates(ids: &[u16]) -> SmallVec<[CmdCode; 16]> {
    ids.iter()
        .map(|id| CmdCode(*id))
        .take(MAX_CANDIDATES)
        .collect()
}
