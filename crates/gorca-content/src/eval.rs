// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline IR metrics and Degtyar loss references (ADR-0037 §3.9). Evaluation only: none of
//! these functions are runtime ranking, user-facing or connected to the presentation field.

use std::collections::BTreeSet;

use crate::fusion::{FuseParams, fuse, fused_cos_f64};
use crate::views::ViewSet;

/// Reciprocal rank of the first relevant item in the top `k`, or `0.0`.
#[must_use]
pub fn mrr_at_k(ranked: &[u32], relevant: &[u32], k: usize) -> f64 {
    let rel: BTreeSet<u32> = relevant.iter().copied().collect();
    for (rank0, &idx) in ranked.iter().take(k).enumerate() {
        if rel.contains(&idx) {
            #[allow(clippy::cast_precision_loss)]
            return 1.0 / (rank0 + 1) as f64;
        }
    }
    0.0
}

/// Precision@k (`hits / k`; `0.0` for `k == 0`).
#[must_use]
pub fn precision_at_k(ranked: &[u32], relevant: &[u32], k: usize) -> f64 {
    if k == 0 {
        return 0.0;
    }
    let rel: BTreeSet<u32> = relevant.iter().copied().collect();
    let hits = ranked.iter().take(k).filter(|i| rel.contains(i)).count();
    #[allow(clippy::cast_precision_loss)]
    {
        hits as f64 / k as f64
    }
}

/// Recall@k (`hits / |relevant|`; `0.0` when relevant is empty or `k == 0`).
#[must_use]
pub fn recall_at_k(ranked: &[u32], relevant: &[u32], k: usize) -> f64 {
    let rel: BTreeSet<u32> = relevant.iter().copied().collect();
    if rel.is_empty() || k == 0 {
        return 0.0;
    }
    let hits = ranked.iter().take(k).filter(|i| rel.contains(i)).count();
    #[allow(clippy::cast_precision_loss)]
    {
        hits as f64 / rel.len() as f64
    }
}

/// Binary-relevance `nDCG@k` with discount `1 / log2(rank + 1)`.
#[must_use]
pub fn ndcg_at_k(ranked: &[u32], relevant: &[u32], k: usize) -> f64 {
    if k == 0 {
        return 0.0;
    }
    let rel: BTreeSet<u32> = relevant.iter().copied().collect();
    let mut dcg = 0.0f64;
    for (rank0, &idx) in ranked.iter().take(k).enumerate() {
        if rel.contains(&idx) {
            #[allow(clippy::cast_precision_loss)]
            let rank = (rank0 + 1) as f64;
            dcg += 1.0 / (rank + 1.0).log2();
        }
    }
    let ideal_count = rel.len().min(k);
    let mut ideal = 0.0f64;
    for rank in 1..=ideal_count {
        #[allow(clippy::cast_precision_loss)]
        let r = rank as f64;
        ideal += 1.0 / (r + 1.0).log2();
    }
    if ideal > 0.0 { dcg / ideal } else { 0.0 }
}

/// Average precision over the full ranked list (`0.0` when relevant is empty).
#[must_use]
pub fn average_precision(ranked: &[u32], relevant: &[u32]) -> f64 {
    let rel: BTreeSet<u32> = relevant.iter().copied().collect();
    if rel.is_empty() {
        return 0.0;
    }
    let mut hits = 0usize;
    let mut total = 0.0f64;
    for (rank0, &idx) in ranked.iter().enumerate() {
        if rel.contains(&idx) {
            hits += 1;
            #[allow(clippy::cast_precision_loss)]
            {
                total += hits as f64 / (rank0 + 1) as f64;
            }
        }
    }
    #[allow(clippy::cast_precision_loss)]
    {
        total / rel.len() as f64
    }
}

/// Diversity@k over topic labels: distinct labels in the first `k` divided by `k`.
#[must_use]
pub fn diversity_at_k(labels: &[u32], k: usize) -> f64 {
    if k == 0 {
        return 0.0;
    }
    let distinct: BTreeSet<u32> = labels.iter().take(k).copied().collect();
    #[allow(clippy::cast_precision_loss)]
    {
        distinct.len() as f64 / k as f64
    }
}

/// 1-NN accuracy over aligned predicted/truth label slices (`0.0` when empty).
#[must_use]
pub fn one_nn_accuracy(predicted: &[u32], truth: &[u32]) -> f64 {
    let n = predicted.len().min(truth.len());
    if n == 0 {
        return 0.0;
    }
    let hits = predicted
        .iter()
        .zip(truth.iter())
        .take(n)
        .filter(|(a, b)| a == b)
        .count();
    #[allow(clippy::cast_precision_loss)]
    {
        hits as f64 / n as f64
    }
}

/// Mean `1 - cos(q_v^full, q_v^masked)` over pairs where the masked view set is non-empty.
/// Returns `None` when no pair is usable. This is an offline reference only; the collapse
/// guard is that identical full/masked directions yield exactly `0.0` (no division by variance).
#[must_use]
pub fn loss_mask(fulls: &[ViewSet], masked: &[ViewSet], p: &FuseParams) -> Option<f64> {
    let n = fulls.len().min(masked.len());
    let mut count = 0usize;
    let mut total = 0.0f64;
    for i in 0..n {
        if fuse(&fulls[i], p).is_none() || fuse(&masked[i], p).is_none() {
            continue;
        }
        let Some(c) = fused_cos_f64(&fulls[i], &masked[i], p) else {
            continue;
        };
        total += 1.0 - c.clamp(-1.0, 1.0);
        count += 1;
    }
    if count == 0 {
        None
    } else {
        #[allow(clippy::cast_precision_loss)]
        Some(total / count as f64)
    }
}

/// Cross-modal retrieval F1@k: harmonic mean of [`precision_at_k`] and [`recall_at_k`]
/// (`0.0` when precision and recall are both zero).
#[must_use]
pub fn cross_modal_f1(ranked: &[u32], relevant: &[u32], k: usize) -> f64 {
    let precision = precision_at_k(ranked, relevant, k);
    let recall = recall_at_k(ranked, relevant, k);
    if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    }
}

/// Recovery cosine of a reconstructed view against the held-out true view. Uses the canonical
/// f32 unit-normalised cosine ([`gorca_vector::cosine`]); returns `None` for empty or mismatched
/// vectors.
#[must_use]
pub fn recovery_cosine(reconstructed: &[f32], truth: &[f32]) -> Option<f64> {
    if reconstructed.is_empty() || reconstructed.len() != truth.len() {
        return None;
    }
    Some(f64::from(gorca_vector::cosine(reconstructed, truth)))
}

/// `L_cls`: mean cross-entropy of fixture logits over labels, computed stably in `f64`.
/// Returns `None` for empty/invalid shapes, non-finite logits or out-of-range labels.
#[must_use]
pub fn loss_cls(logits: &[&[f64]], labels: &[u32]) -> Option<f64> {
    if logits.is_empty() || logits.len() != labels.len() {
        return None;
    }
    let mut total = 0.0f64;
    for (row, &label) in logits.iter().zip(labels) {
        if row.is_empty() || !row.iter().all(|x| x.is_finite()) {
            return None;
        }
        let label_idx = usize::try_from(label).ok()?;
        let &target = row.get(label_idx)?;
        let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let sum_exp: f64 = row.iter().map(|&x| (x - max).exp()).sum();
        if sum_exp <= 0.0 || !sum_exp.is_finite() {
            return None;
        }
        total += max + sum_exp.ln() - target;
    }
    #[allow(clippy::cast_precision_loss)]
    Some(total / logits.len() as f64)
}

/// `L_con`: InfoNCE with an explicit caller-supplied temperature over one positive and zero or
/// more negatives. Canonical cosines are divided by `temperature`; log-sum-exp is computed
/// stably in `f64`. Returns `None` for invalid temperature/vectors.
#[must_use]
pub fn loss_con(
    query: &[f32],
    positive: &[f32],
    negatives: &[&[f32]],
    temperature: f64,
) -> Option<f64> {
    if !temperature.is_finite() || temperature <= 0.0 {
        return None;
    }
    if query.is_empty()
        || positive.len() != query.len()
        || negatives.iter().any(|n| n.len() != query.len())
    {
        return None;
    }
    let pos_score = f64::from(gorca_vector::cosine(query, positive)) / temperature;
    let neg_scores: Vec<f64> = negatives
        .iter()
        .map(|n| f64::from(gorca_vector::cosine(query, n)) / temperature)
        .collect();
    if pos_score.is_finite() && neg_scores.iter().any(|s| !s.is_finite()) {
        return None;
    }
    let max = neg_scores
        .iter()
        .copied()
        .fold(pos_score, |acc, s| if s > acc { s } else { acc });
    let mut sum = (pos_score - max).exp();
    for &s in &neg_scores {
        sum += (s - max).exp();
    }
    if sum <= 0.0 || !sum.is_finite() {
        return None;
    }
    Some(max + sum.ln() - pos_score)
}

/// Weight of `L_cls` in the offline combined loss (ADR-0037 §3.9, Eq. 2.4 p. 41).
pub const LOSS_CLS_WEIGHT: f64 = 1.0;
/// Weight of `L_mask` in the offline combined loss.
pub const LOSS_MASK_WEIGHT: f64 = 0.5;
/// Weight of `L_con` in the offline combined loss.
pub const LOSS_CON_WEIGHT: f64 = 0.3;

/// Combined offline reference loss `1.0*L_cls + 0.5*L_mask + 0.3*L_con`. Returns `None` when
/// any component is non-finite.
#[must_use]
pub fn combined_loss(loss_cls: f64, loss_mask: f64, loss_con: f64) -> Option<f64> {
    if !loss_cls.is_finite() || !loss_mask.is_finite() || !loss_con.is_finite() {
        return None;
    }
    Some(LOSS_CLS_WEIGHT * loss_cls + LOSS_MASK_WEIGHT * loss_mask + LOSS_CON_WEIGHT * loss_con)
}

/// Accuracy summary of one label-leak diagnostic arm.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LabelLeakCase {
    /// Accuracy `correct / total` (`0.0` when `total == 0`).
    pub accuracy: f64,
    /// Correct predictions.
    pub correct: u32,
    /// Evaluated test nodes.
    pub total: u32,
}

/// Result of the offline Table 4.8 label-leak protocol (ADR-0037 §3.9).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LabelLeakReport {
    /// Semantic edges only, inductive split (topic edges never touch a test node).
    pub semantic_only_inductive: LabelLeakCase,
    /// Semantic edges plus train-only topic edges, inductive split.
    pub plus_topic_inductive: LabelLeakCase,
    /// Semantic edges only, transductive (all labels visible to label propagation).
    pub semantic_only_transductive: LabelLeakCase,
    /// Semantic edges plus all-pair topic edges, transductive.
    pub plus_topic_transductive: LabelLeakCase,
    /// Topic edges only, transductive (direct label reuse; always leaky when singletons exist).
    pub topic_only_transductive: LabelLeakCase,
    /// `plus_topic_inductive - semantic_only_inductive` accuracy delta.
    pub inductive_delta: f64,
    /// `plus_topic_transductive - semantic_only_inductive` accuracy delta.
    pub transductive_delta: f64,
    /// True when any arm shows leakage beyond the semantic-only inductive baseline.
    pub leakage_flagged: bool,
}

fn case_accuracy(correct: u32, total: u32) -> LabelLeakCase {
    let accuracy = if total == 0 {
        0.0
    } else {
        f64::from(correct) / f64::from(total)
    };
    LabelLeakCase {
        accuracy,
        correct,
        total,
    }
}

fn label_vote(candidates: impl Iterator<Item = (u32, u32)>) -> Option<u32> {
    let mut counts: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    for (_, label) in candidates {
        *counts.entry(label).or_insert(0) += 1;
    }
    let mut best: Option<(u32, u32)> = None;
    for (label, count) in counts {
        if best.is_none_or(|(_, best_count)| count > best_count) {
            best = Some((label, count));
        }
    }
    best.map(|(label, _)| label)
}

fn nearest_labelled(
    node: usize,
    views: &[Option<ViewSet>],
    labels: &[Option<u32>],
    candidates: &[u32],
    fuse: &FuseParams,
) -> Option<u32> {
    let q = views.get(node)?.as_ref()?;
    let mut best: Option<(u16, u32)> = None;
    for &candidate in candidates {
        if candidate as usize == node {
            continue;
        }
        if labels.get(candidate as usize).copied().flatten().is_none() {
            continue;
        }
        let Some(candidate_view) = views.get(candidate as usize).and_then(Option::as_ref) else {
            continue;
        };
        let score = crate::fusion::fused_cos_q16(q, candidate_view, fuse);
        match best {
            Some((best_score, best_idx)) if (score, candidate) <= (best_score, best_idx) => {}
            _ => best = Some((score, candidate)),
        }
    }
    best.and_then(|(_, idx)| labels.get(idx as usize).copied().flatten())
}

struct LeakContext<'a> {
    labels: &'a [Option<u32>],
    semantic: &'a [Vec<u32>],
    topic: &'a [Vec<u32>],
    train: &'a BTreeSet<u32>,
    views: &'a [Option<ViewSet>],
    all_labelled: &'a [u32],
    fuse: &'a FuseParams,
}

fn predict_label(
    ctx: &LeakContext<'_>,
    node: usize,
    use_semantic: bool,
    use_topic: bool,
    train_only_candidates: bool,
) -> Option<u32> {
    let node_u32 = u32::try_from(node).ok()?;
    let mut votes: Vec<(u32, u32)> = Vec::new();
    if use_semantic {
        for &n in &ctx.semantic[node] {
            if train_only_candidates && !ctx.train.contains(&n) {
                continue;
            }
            if let Some(label) = ctx.labels.get(n as usize).copied().flatten() {
                votes.push((n, label));
            }
        }
    }
    if use_topic && (!train_only_candidates || ctx.train.contains(&node_u32)) {
        for &n in &ctx.topic[node] {
            if train_only_candidates && !ctx.train.contains(&n) {
                continue;
            }
            if let Some(label) = ctx.labels.get(n as usize).copied().flatten() {
                votes.push((n, label));
            }
        }
    }
    if let Some(label) = label_vote(votes.into_iter()) {
        return Some(label);
    }
    if train_only_candidates {
        let train_nodes: Vec<u32> = ctx
            .all_labelled
            .iter()
            .copied()
            .filter(|n| ctx.train.contains(n))
            .collect();
        nearest_labelled(node, ctx.views, ctx.labels, &train_nodes, ctx.fuse)
    } else {
        nearest_labelled(node, ctx.views, ctx.labels, ctx.all_labelled, ctx.fuse)
    }
}

/// Offline label-leak diagnostic reproducing the Table 4.8 protocol (ADR-0037 §3.9).
///
/// Builds the semantic Fusion graph with calibrated `similarity.v2` parameters, derives topic
/// edges from `labels`, and compares semantic-only vs semantic+topic label propagation in
/// inductive (topic edges limited to train nodes and never incident to a test node) and
/// transductive (all labels/topic edges visible) settings. `test_nodes` are the labelled nodes
/// being evaluated; every other labelled node is train. Returns an error if the Fusion space is
/// uncalibrated or graph construction fails.
///
/// # Errors
/// [`ContentError::Uncalibrated`] or propagated graph construction errors.
pub fn label_leak_diagnostic(
    views: &[Option<ViewSet>],
    labels: &[Option<u32>],
    test_nodes: &[u32],
    table: &crate::similarity::SimilarityTable,
    fuse: &FuseParams,
) -> Result<LabelLeakReport, crate::error::ContentError> {
    let graph = crate::similarity::build_calibrated_graph(
        views,
        table,
        crate::similarity::SpaceId::Fusion,
        fuse,
        &|_, _| false,
        &|| false,
    )?;
    let n = views.len();
    let mut semantic: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n];
    for edge in graph.edges() {
        let (from, to) = (edge.from as usize, edge.to as usize);
        if from < n && to < n && from != to {
            semantic[from].insert(edge.to);
            semantic[to].insert(edge.from);
        }
    }
    let semantic_neighbours: Vec<Vec<u32>> = semantic
        .into_iter()
        .map(|set| set.into_iter().collect())
        .collect();
    let mut groups: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
    let mut all_labelled: Vec<u32> = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        if let Some(label) = *label {
            let idx = u32::try_from(i).map_err(|_| crate::error::ContentError::TooManyNodes)?;
            groups.entry(label).or_default().push(idx);
            all_labelled.push(idx);
        }
    }
    let mut topic_neighbours: Vec<Vec<u32>> = vec![Vec::new(); n];
    for (i, label) in labels.iter().enumerate() {
        if let Some(label) = *label
            && let Some(members) = groups.get(&label)
        {
            let idx = u32::try_from(i).map_err(|_| crate::error::ContentError::TooManyNodes)?;
            topic_neighbours[i] = members.iter().copied().filter(|&m| m != idx).collect();
        }
    }
    let unique_tests: BTreeSet<u32> = test_nodes
        .iter()
        .copied()
        .filter(|&t| (t as usize) < n && labels.get(t as usize).copied().flatten().is_some())
        .collect();
    let train: BTreeSet<u32> = all_labelled
        .iter()
        .copied()
        .filter(|t| !unique_tests.contains(t))
        .collect();
    let mut semantic_only_inductive_correct = 0u32;
    let mut plus_topic_inductive_correct = 0u32;
    let mut semantic_only_transductive_correct = 0u32;
    let mut plus_topic_transductive_correct = 0u32;
    let mut topic_only_transductive_correct = 0u32;
    let ctx = LeakContext {
        labels,
        semantic: &semantic_neighbours,
        topic: &topic_neighbours,
        train: &train,
        views,
        all_labelled: &all_labelled,
        fuse,
    };
    for &test in &unique_tests {
        let truth = labels[test as usize];
        let node = test as usize;
        let arms = [
            predict_label(&ctx, node, true, false, true),
            predict_label(&ctx, node, true, true, true),
            predict_label(&ctx, node, true, false, false),
            predict_label(&ctx, node, true, true, false),
            predict_label(&ctx, node, false, true, false),
        ];
        for (slot, prediction) in [
            &mut semantic_only_inductive_correct,
            &mut plus_topic_inductive_correct,
            &mut semantic_only_transductive_correct,
            &mut plus_topic_transductive_correct,
            &mut topic_only_transductive_correct,
        ]
        .into_iter()
        .zip(arms)
        {
            if truth.is_some() && prediction == truth {
                *slot += 1;
            }
        }
    }
    let total =
        u32::try_from(unique_tests.len()).map_err(|_| crate::error::ContentError::TooManyNodes)?;
    let semantic_only_inductive = case_accuracy(semantic_only_inductive_correct, total);
    let plus_topic_inductive = case_accuracy(plus_topic_inductive_correct, total);
    let semantic_only_transductive = case_accuracy(semantic_only_transductive_correct, total);
    let plus_topic_transductive = case_accuracy(plus_topic_transductive_correct, total);
    let topic_only_transductive = case_accuracy(topic_only_transductive_correct, total);
    let inductive_delta = plus_topic_inductive.accuracy - semantic_only_inductive.accuracy;
    let transductive_delta = plus_topic_transductive.accuracy - semantic_only_inductive.accuracy;
    let leakage_flagged = inductive_delta > 0.0
        || transductive_delta > 0.0
        || topic_only_transductive.accuracy > semantic_only_inductive.accuracy;
    Ok(LabelLeakReport {
        semantic_only_inductive,
        plus_topic_inductive,
        semantic_only_transductive,
        plus_topic_transductive,
        topic_only_transductive,
        inductive_delta,
        transductive_delta,
        leakage_flagged,
    })
}
