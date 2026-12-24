// SPDX-License-Identifier: GPL-3.0-or-later
//! Online training, RAM-only replay and validation guard of the `gru.v1` experience model
//! (ADR-0039 §4.3, `exp.gru.v1`).
//!
//! The replay ring stores fixed 32-byte records (4 MiB = 131 072 records, never serialized).
//! Training runs `B = 16`, `T = 16` truncated BPTT with canonical f32 arithmetic, global L2
//! clipping and Adam (`alpha = 0.01`, `beta1 = 0.9`, `beta2 = 0.999`, `eps = 1e-8`). Every
//! trigger runs 16 optimizer steps sampled from a SplitMix64 stream seeded `gorca-tr`, then
//! compares the held-out temporal tail with the heuristic baseline for the `G = 3` guard.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::collections::VecDeque;
use std::time::Duration;

use gorca_cpu::specs::exp_portable;
use gorca_layer::bounds::MAX_REPLAY_BYTES as MAX_REPLAY_BYTES_U64;
use gorca_layer::{ExpEvent, OutcomeCode};

use crate::error::ExpError;
use crate::features::{
    FEATURE_FIELDS, FeatureIndices, MAX_CANDIDATES, MODEL_VOCAB, candidate_mask,
    event_feature_indices, mask_slots, mask_to_bools, slot_of_command,
};
use crate::model::{BatchInput, GruConfig, ModelPolicy, ModelState, SplitMix64, TRAIN_SEED};

/// Batch size (`B`).
pub const BATCH_SIZE: usize = 16;
/// Truncated BPTT horizon (`T`).
pub const BPTT_LEN: usize = 16;
/// Optimizer steps executed per 256-event trigger (reference schedule).
pub const STEPS_PER_TRIGGER: u8 = 16;
/// Adam first-moment decay.
pub const ADAM_BETA1: f32 = 0.9;
/// Adam second-moment decay.
pub const ADAM_BETA2: f32 = 0.999;
/// `1 - beta1` computed in f32 exactly as the reference does.
pub const ONE_MINUS_BETA1: f32 = 1.0 - ADAM_BETA1;
/// `1 - beta2` computed in f32 exactly as the reference does.
pub const ONE_MINUS_BETA2: f32 = 1.0 - ADAM_BETA2;
/// Adam epsilon.
pub const ADAM_EPS: f32 = 1e-8;
/// Learning rate (`exp.gru.v1`).
pub const ADAM_LR: f32 = 0.01;
/// Global gradient L2 clip norm.
pub const GRAD_CLIP_NORM: f32 = 1.0;
/// Consecutive worse-than-baseline validation checks before rollback/disable.
pub const VALIDATION_GUARD_CHECKS: u8 = 3;
/// Training trigger: events between automatic batches (or 5 s idle).
pub const TRAIN_EVENT_TRIGGER: u64 = 256;
/// Training trigger: idle window before an automatic batch.
pub const TRAIN_IDLE: Duration = Duration::from_secs(5);
/// Maximum training slice budget (chunking/preemption unit).
pub const TRAIN_SLICE_BUDGET: Duration = Duration::from_millis(5);
/// Hard replay byte cap (4 MiB exactly).
pub const REPLAY_MAX_BYTES: usize = MAX_REPLAY_BYTES_U64 as usize;
/// Fixed replay record size (SPEC §6).
pub const REPLAY_ENTRY_BYTES: usize = 32;
/// Maximum replay entries under the default cap.
pub const REPLAY_MAX_ENTRIES: usize = REPLAY_MAX_BYTES / REPLAY_ENTRY_BYTES;
/// Temporal validation fraction (last ~10 %).
pub const VALIDATION_FRACTION: f64 = 0.10;

fn valid_outcome_weight(outcome: Option<OutcomeCode>) -> f32 {
    match outcome {
        Some(OutcomeCode::Advanced | OutcomeCode::Activated) => 1.0,
        Some(OutcomeCode::Repeated | OutcomeCode::Back) => 0.5,
        Some(OutcomeCode::Skipped | OutcomeCode::Stayed | OutcomeCode::Cancelled) | None => 0.25,
    }
}

/// Outcome weighting applied to the cross-entropy of a transition (frozen table).
#[must_use]
pub fn outcome_weight(outcome: u8) -> f32 {
    valid_outcome_weight(OutcomeCode::from_code(outcome))
}

const LN2_F32: f32 = std::f32::consts::LN_2;
const LN_C3: f32 = 1.0 / 3.0;
const LN_C5: f32 = 1.0 / 5.0;
const LN_C7: f32 = 1.0 / 7.0;
const LN_C9: f32 = 1.0 / 9.0;
const LN_C11: f32 = 1.0 / 11.0;
const LN_C13: f32 = 1.0 / 13.0;
const LN_C15: f32 = 1.0 / 15.0;

/// Deterministic natural logarithm for validation/CE (range-reduced atanh series, no libm).
#[must_use]
pub fn ln_det(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if x == 0.0 {
        return f32::NEG_INFINITY;
    }
    if x < 0.0 {
        return f32::NAN;
    }
    if x == f32::INFINITY {
        return x;
    }
    let bits = x.to_bits();
    let mut exp = i32::try_from((bits >> 23) & 0xff).unwrap_or(0);
    let mut k = 0i32;
    let mut x = x;
    if exp == 0 {
        x *= 16_777_216.0_f32;
        let b = x.to_bits();
        exp = i32::try_from((b >> 23) & 0xff).unwrap_or(0);
        k = -24;
    }
    k += exp - 127;
    let b = x.to_bits();
    let m = f32::from_bits((b & 0x007f_ffff) | (127 << 23));
    let z = (m - 1.0_f32) / (m + 1.0_f32);
    let z2 = z * z;
    let mut p = LN_C15;
    for c in [LN_C13, LN_C11, LN_C9, LN_C7, LN_C5, LN_C3] {
        p = c + z2 * p;
    }
    let series = (2.0_f32 * z) * (1.0_f32 + z2 * p);
    (k as f32) * LN2_F32 + series
}

/// One text-free training transition stored in 32 bytes (RAM-only, never persisted).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ReplayEntry {
    /// Ten frozen feature rows `[mode, role, depth, prev_cmd, prev_outcome, status, landmark,
    /// channel, dwell, item_class]`.
    pub feats: FeatureIndices,
    /// Target vocabulary slot (0..47).
    pub target: u8,
    reserved: u8,
    /// Outcome sample weight.
    pub weight: f32,
    /// 48-bit candidate mask.
    pub mask: u64,
    /// Contiguous segment/session id.
    pub segment: u32,
    /// Step index inside the segment.
    pub step: u32,
}

const _: () = assert!(std::mem::size_of::<ReplayEntry>() == REPLAY_ENTRY_BYTES);

impl ReplayEntry {
    /// Build a replay record from explicit fields.
    ///
    /// # Errors
    /// Returns [`ExpError::ModelInvalid`] for an out-of-range target slot.
    pub fn from_parts(
        feats: FeatureIndices,
        target: u8,
        weight: f32,
        mask: u64,
        segment: u32,
        step: u32,
    ) -> Result<Self, ExpError> {
        if usize::from(target) >= MODEL_VOCAB {
            return Err(ExpError::ModelInvalid("target slot out of range"));
        }
        Ok(Self {
            feats,
            target,
            reserved: 0,
            weight,
            mask,
            segment,
            step,
        })
    }

    /// Build a transition from a validated event, caller candidates and the previous event's
    /// outcome. The segment/step are filled by the runtime replay (see [`Self::with_position`]).
    ///
    /// # Errors
    /// Returns [`ExpError`] for an invalid event or candidate set.
    pub fn from_event(
        event: &ExpEvent,
        candidates: &[u16],
        prev_outcome: Option<u8>,
    ) -> Result<Self, ExpError> {
        event.validate()?;
        let feats = event_feature_indices(event, prev_outcome);
        let target = slot_of_command(event.command);
        let mask = candidate_mask(candidates)?;
        let weight = outcome_weight(event.outcome);
        Self::from_parts(feats, target, weight, mask, 0, 0)
    }

    /// Same as [`Self::from_event`] with explicit segment and step indices.
    ///
    /// # Errors
    /// Returns [`ExpError`] for an invalid event or candidate set.
    pub fn from_event_at(
        event: &ExpEvent,
        candidates: &[u16],
        prev_outcome: Option<u8>,
        segment: u32,
        step: u32,
    ) -> Result<Self, ExpError> {
        let mut entry = Self::from_event(event, candidates, prev_outcome)?;
        entry.segment = segment;
        entry.step = step;
        Ok(entry)
    }

    /// Set the segment/step position (builder style).
    #[must_use]
    pub const fn with_position(mut self, segment: u32, step: u32) -> Self {
        self.segment = segment;
        self.step = step;
        self
    }

    /// Target vocabulary slot.
    #[must_use]
    pub const fn target_slot(&self) -> u8 {
        self.target
    }

    /// Numeric target command id.
    #[must_use]
    pub fn target_command(&self) -> u16 {
        crate::features::command_of_slot(self.target)
    }

    /// Whether the target slot is masked (training-valid).
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.target != 0 && (self.mask >> self.target) & 1 != 0
    }
}

/// RAM-only bounded drop-oldest replay buffer (`<= 4 MiB`, never persisted).
#[derive(Default)]
pub struct ReplayBuffer {
    entries: VecDeque<ReplayEntry>,
    cap_bytes: usize,
    dropped: u64,
}

impl std::fmt::Debug for ReplayBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayBuffer")
            .field("len", &self.entries.len())
            .field("bytes", &self.bytes())
            .field("cap_bytes", &self.cap_bytes)
            .field("dropped", &self.dropped)
            .finish()
    }
}

impl ReplayBuffer {
    /// Buffer with the default 4 MiB cap.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity_bytes(REPLAY_MAX_BYTES)
    }

    /// Buffer with `cap_bytes` clamped to `REPLAY_ENTRY_BYTES..=MAX_REPLAY_BYTES`.
    #[must_use]
    pub fn with_capacity_bytes(cap_bytes: usize) -> Self {
        let cap = cap_bytes.clamp(REPLAY_ENTRY_BYTES, REPLAY_MAX_BYTES);
        Self {
            entries: VecDeque::new(),
            cap_bytes: cap,
            dropped: 0,
        }
    }

    /// Byte cap of this buffer.
    #[must_use]
    pub const fn capacity_bytes(&self) -> usize {
        self.cap_bytes
    }

    /// Maximum entries under the byte cap.
    #[must_use]
    pub const fn capacity_entries(&self) -> usize {
        self.cap_bytes / REPLAY_ENTRY_BYTES
    }

    /// Current accounted bytes (`len * 32`).
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.entries.len().saturating_mul(REPLAY_ENTRY_BYTES)
    }

    /// Number of stored transitions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the buffer is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Dropped-oldest count (bounded overflow).
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Push one trainable transition, dropping oldest entries to stay within the byte cap.
    /// Invalid entries (unknown target, target outside the mask, oversized mask) are rejected
    /// without changing the buffer and count as dropped; returns whether the entry was stored.
    pub fn push(&mut self, entry: ReplayEntry) -> bool {
        if !evaluation_valid(&entry) {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        let cap = self.capacity_entries();
        if cap == 0 {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        while self.entries.len() >= cap {
            let _ = self.entries.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.entries.push_back(entry);
        true
    }

    /// Clear all transitions (reset/revocation path).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.dropped = 0;
    }

    /// Stored entries in temporal order.
    #[must_use]
    pub fn entries(&self) -> &VecDeque<ReplayEntry> {
        &self.entries
    }

    /// Length of the temporal validation split (last ~10 %, floor).
    #[must_use]
    pub fn validation_len(&self) -> usize {
        self.entries.len() / 10
    }

    /// Length of the training split (earlier entries).
    #[must_use]
    pub fn train_len(&self) -> usize {
        self.entries.len().saturating_sub(self.validation_len())
    }

    /// Index where the validation split starts.
    #[must_use]
    pub fn validation_start(&self) -> usize {
        self.train_len()
    }

    /// Entry at index.
    #[must_use]
    pub fn entry_at(&self, index: usize) -> Option<&ReplayEntry> {
        self.entries.get(index)
    }

    /// Iterate the temporal validation split without copying.
    pub fn iter_validation(&self) -> impl Iterator<Item = &ReplayEntry> {
        self.entries.iter().skip(self.validation_start())
    }

    /// Iterate the training split (indices `0..train_len()`).
    pub fn iter_train(&self) -> impl Iterator<Item = &ReplayEntry> {
        self.entries.iter().take(self.train_len())
    }

    /// Whether a training sequence exists (at least one training entry).
    #[must_use]
    pub fn has_sequence(&self) -> bool {
        self.train_len() > 0
    }
}

/// Action taken by the validation guard on one check.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GuardAction {
    /// Model CE was finite and <= heuristic CE.
    Good,
    /// Model CE worse; consecutive bad counter incremented but below `G`.
    Bad,
    /// `G` consecutive bad checks: restore last-good and disable for session.
    RollbackDisable,
    /// Model already disabled; no-op.
    Disabled,
}

/// Result of one guard check (mirrors `guard` golden vectors).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GuardCheck {
    /// Whether the check was good.
    pub good: bool,
    /// Consecutive bad counter after the check.
    pub bad: u8,
    /// Action.
    pub action: GuardAction,
    /// Whether the model remains enabled.
    pub enabled: bool,
    /// Whether a rollback happened at least once.
    pub rolled_back: bool,
}

/// Consecutive-worse validation guard (`G = 3`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ValidationGuard {
    checks: u8,
    bad: u8,
    disabled: bool,
    rolled_back: bool,
}

impl Default for ValidationGuard {
    fn default() -> Self {
        Self::new(VALIDATION_GUARD_CHECKS)
    }
}

impl ValidationGuard {
    /// Guard requiring `checks` consecutive worse checks (clamped >= 1).
    #[must_use]
    pub const fn new(checks: u8) -> Self {
        Self {
            checks: if checks == 0 { 1 } else { checks },
            bad: 0,
            disabled: false,
            rolled_back: false,
        }
    }

    /// Evaluate one `(model_ce, heuristic_ce)` check against the current enabled state.
    pub fn check(&mut self, model_ce: f32, heuristic_ce: f32, model_enabled: bool) -> GuardCheck {
        if self.disabled || !model_enabled {
            return GuardCheck {
                good: false,
                bad: self.bad,
                action: GuardAction::Disabled,
                enabled: false,
                rolled_back: self.rolled_back,
            };
        }
        let good = model_ce.is_finite() && model_ce <= heuristic_ce;
        let action = if good {
            self.bad = 0;
            GuardAction::Good
        } else {
            self.bad = self.bad.saturating_add(1);
            if self.bad >= self.checks {
                self.disabled = true;
                self.rolled_back = true;
                GuardAction::RollbackDisable
            } else {
                GuardAction::Bad
            }
        };
        GuardCheck {
            good,
            bad: self.bad,
            action,
            enabled: !self.disabled,
            rolled_back: self.rolled_back,
        }
    }

    /// Mark a fault rollback (non-finite training step) without incrementing `bad`.
    pub fn mark_rollback(&mut self) {
        self.disabled = true;
        self.rolled_back = true;
    }

    /// Consecutive bad checks.
    #[must_use]
    pub const fn consecutive_worse(self) -> u8 {
        self.bad
    }

    /// Threshold.
    #[must_use]
    pub const fn checks(self) -> u8 {
        self.checks
    }

    /// Whether the guard rolled back/disabled.
    #[must_use]
    pub const fn is_tripped(self) -> bool {
        self.disabled
    }

    /// Reset the guard (fresh model session).
    pub fn reset(&mut self) {
        self.bad = 0;
        self.disabled = false;
        self.rolled_back = false;
    }
}

/// Reason the model diverged and was rolled back.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Divergence {
    /// Non-finite gradient, loss, parameter or update.
    NonFinite,
    /// Held-out cross-entropy worse than baseline for `G` consecutive checks.
    ValidationWorse,
    /// Held-out cross-entropy was not finite.
    ValidationNonFinite,
}

/// Result of finishing one training trigger.
#[derive(Clone, Debug, PartialEq)]
pub enum TrainOutcome {
    /// Batch applied and validation passed (or no validation split existed).
    Applied {
        /// Last batch mean loss.
        loss: f32,
        /// Held-out model cross-entropy when a validation split exists.
        model_ce: Option<f32>,
        /// Held-out baseline cross-entropy when a validation split exists.
        baseline_ce: Option<f32>,
    },
    /// No usable sequence or nothing changed.
    NoData,
    /// Model diverged; restored last-good and disabled for the session.
    Diverged(Divergence),
}

/// Incremental trigger job: up to [`STEPS_PER_TRIGGER`] optimizer steps.
#[derive(Clone, Debug)]
pub struct BatchJob {
    steps_total: u8,
    steps_done: u8,
    last_loss: f32,
    valid_steps: u64,
    non_finite: bool,
}

impl BatchJob {
    /// Total optimizer steps for this trigger.
    #[must_use]
    pub const fn steps_total(&self) -> u8 {
        self.steps_total
    }

    /// Completed optimizer steps.
    #[must_use]
    pub const fn steps_done(&self) -> u8 {
        self.steps_done
    }

    /// Whether every step was attempted.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.steps_done >= self.steps_total || self.non_finite
    }
}

/// Online trainer owning model weights, Adam state, replay sampler and guard.
pub struct ModelTrainer {
    model: ModelState,
    observations: u64,
    guard: ValidationGuard,
    last_good: ModelState,
    disabled: bool,
    rng: SplitMix64,
    seed: u64,
}

impl std::fmt::Debug for ModelTrainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelTrainer")
            .field("hidden", &self.model.hidden())
            .field("observations", &self.observations)
            .field("adam_step", &self.model.adam_step)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

impl ModelTrainer {
    /// Fresh trainer with deterministic initialisation and zero moments.
    ///
    /// # Errors
    /// Returns [`ExpError`] if the model cannot be initialised.
    pub fn new(config: GruConfig, seed: u64) -> Result<Self, ExpError> {
        let state = ModelState::fresh(config, seed)?;
        Self::from_state(state)
    }

    /// Restore a trainer from a validated persisted model state.
    ///
    /// # Errors
    /// Returns [`ExpError`] if the state is invalid.
    pub fn from_state(state: ModelState) -> Result<Self, ExpError> {
        state.validate()?;
        let observations = state.observations;
        let seed = state.seed;
        let disabled = !state.enabled;
        let last_good = state.clone();
        Ok(Self {
            model: state,
            observations,
            guard: ValidationGuard::new(VALIDATION_GUARD_CHECKS),
            last_good,
            disabled,
            rng: SplitMix64::new(TRAIN_SEED),
            seed,
        })
    }

    fn snapshot(&self) -> ModelState {
        let mut state = self.model.clone();
        state.observations = self.observations;
        state
    }

    /// Current persistable state (weights + moments + metadata; no replay).
    #[must_use]
    pub fn state(&self) -> ModelState {
        self.snapshot()
    }

    /// Lightweight prediction snapshot for the Reader seam.
    ///
    /// # Errors
    /// Returns [`ExpError`] if the weights fail validation.
    pub fn policy(&self) -> Result<ModelPolicy, ExpError> {
        ModelPolicy::new(&self.model, self.observations)
    }

    /// Current model.
    #[must_use]
    pub fn model(&self) -> &ModelState {
        &self.model
    }

    /// Observed transitions ingested into the scope (monotonic).
    #[must_use]
    pub const fn observations(&self) -> u64 {
        self.observations
    }

    /// Adam step counter.
    #[must_use]
    pub fn adam_step(&self) -> u64 {
        self.model.adam_step
    }

    /// Validation guard snapshot.
    #[must_use]
    pub fn guard(&self) -> &ValidationGuard {
        &self.guard
    }

    /// Whether the model is disabled for this session.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.disabled || !self.model.enabled
    }

    /// Last good state retained for rollback.
    #[must_use]
    pub fn last_good_state(&self) -> &ModelState {
        &self.last_good
    }

    /// Initialisation seed used by this model.
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// Record `count` ingested transitions (monotonic saturating; never rolled back).
    pub fn note_observations(&mut self, count: u64) {
        self.observations = self.observations.saturating_add(count);
        self.model.observations = self.observations;
    }

    /// Test-only fault injection: poison one weight with NaN.
    #[doc(hidden)]
    pub fn poison_weights(&mut self) {
        if let Some(first) = self.model.params.first_mut() {
            *first = f32::NAN;
        }
    }

    /// Restore a pre-job snapshot after a cancelled/preempted trigger (no state committed).
    pub fn restore_unfinished(&mut self, snapshot: &ModelState) {
        self.model = snapshot.clone();
        self.model.observations = self.observations;
        self.model.enabled = !self.disabled && snapshot.enabled;
    }

    /// Restore the last-good snapshot and disable the model for the session.
    pub fn rollback_and_disable(&mut self) {
        let good = self.last_good.clone();
        self.model = good;
        self.model.observations = self.observations;
        self.model.enabled = false;
        self.disabled = true;
        self.guard.mark_rollback();
    }

    /// Sample one `B = 16`, `T = 16` uniform-start batch from the training split.
    fn sample_batch(&mut self, replay: &ReplayBuffer) -> Option<BatchInput> {
        let train_len = replay.train_len();
        if train_len == 0 {
            return None;
        }
        let mut batch = BatchInput::zeros(BATCH_SIZE, BPTT_LEN).ok()?;
        for b in 0..BATCH_SIZE {
            let r = self.rng.next_u64();
            let start = usize::try_from(r % u64::try_from(train_len).ok()?).ok()?;
            let segment = replay.entry_at(start)?.segment;
            let mut i = start;
            let mut t = 0usize;
            while i < train_len && t < BPTT_LEN {
                let entry = replay.entry_at(i)?;
                if entry.segment != segment {
                    break;
                }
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
        Some(batch)
    }

    /// Begin one trigger job (16 optimizer steps).
    #[must_use]
    pub fn begin_batch(&mut self, replay: &ReplayBuffer) -> Option<BatchJob> {
        if self.is_disabled() || !replay.has_sequence() {
            return None;
        }
        Some(BatchJob {
            steps_total: STEPS_PER_TRIGGER,
            steps_done: 0,
            last_loss: 0.0,
            valid_steps: 0,
            non_finite: false,
        })
    }

    /// Run up to `max_steps` optimizer steps of `job`; returns steps processed in this call.
    pub fn process_job(
        &mut self,
        replay: &ReplayBuffer,
        job: &mut BatchJob,
        max_steps: usize,
    ) -> usize {
        let mut done = 0usize;
        while done < max_steps && !job.is_done() && !self.is_disabled() {
            let Some(batch) = self.sample_batch(replay) else {
                break;
            };
            let Ok(diag) = self.model.train_step(&batch, ADAM_LR, true, true) else {
                job.non_finite = true;
                break;
            };
            job.steps_done = job.steps_done.saturating_add(1);
            job.last_loss = diag.loss;
            job.valid_steps = job
                .valid_steps
                .saturating_add(u64::try_from(diag.n_valid).unwrap_or(u64::MAX));
            done += 1;
            if diag.non_finite {
                job.non_finite = true;
                break;
            }
        }
        done
    }

    /// Finish a trigger: fault check, validation guard and rollback/disable.
    pub fn finish_batch(
        &mut self,
        replay: &ReplayBuffer,
        mut job: BatchJob,
        baseline_ce: &dyn Fn(&ReplayEntry) -> f32,
    ) -> TrainOutcome {
        if !job.is_done() {
            let _ = self.process_job(replay, &mut job, usize::MAX);
        }
        if job.non_finite {
            self.rollback_and_disable();
            return TrainOutcome::Diverged(Divergence::NonFinite);
        }
        if job.steps_done == 0 {
            return TrainOutcome::NoData;
        }
        let mut model_ce_out = None;
        let mut baseline_ce_out = None;
        let mut validation_clean = true;
        // Validation runs only when the held-out split has at least one evaluable entry for both
        // the model and the baseline. Invalid entries (unknown target or target outside the
        // candidate mask) are ignored; an empty valid set is no data, never divergence.
        if let (Some(model_ce), Some(baseline)) = (
            self.validation_model_ce(replay),
            validation_baseline_ce(replay, baseline_ce),
        ) {
            if !model_ce.is_finite() || !baseline.is_finite() {
                self.rollback_and_disable();
                return TrainOutcome::Diverged(Divergence::ValidationNonFinite);
            }
            let check = self.guard.check(model_ce, baseline, self.model.enabled);
            match check.action {
                GuardAction::Good => {
                    model_ce_out = Some(model_ce);
                    baseline_ce_out = Some(baseline);
                    validation_clean = true;
                }
                GuardAction::Bad => {
                    model_ce_out = Some(model_ce);
                    baseline_ce_out = Some(baseline);
                    validation_clean = false;
                }
                GuardAction::RollbackDisable => {
                    self.rollback_and_disable();
                    return TrainOutcome::Diverged(Divergence::ValidationWorse);
                }
                GuardAction::Disabled => {
                    return TrainOutcome::Diverged(Divergence::ValidationWorse);
                }
            }
        }
        if validation_clean {
            self.last_good = self.snapshot();
        }
        TrainOutcome::Applied {
            loss: job.last_loss,
            model_ce: model_ce_out,
            baseline_ce: baseline_ce_out,
        }
    }

    /// Convenience: one complete trigger (begin, all steps, finish).
    pub fn train_batch(
        &mut self,
        replay: &ReplayBuffer,
        baseline_ce: &dyn Fn(&ReplayEntry) -> f32,
    ) -> TrainOutcome {
        let Some(job) = self.begin_batch(replay) else {
            return TrainOutcome::NoData;
        };
        self.finish_batch(replay, job, baseline_ce)
    }

    /// Held-out model CE over contiguous validation chunks (hidden reset per chunk).
    #[must_use]
    pub fn validation_model_ce(&self, replay: &ReplayBuffer) -> Option<f32> {
        let entries: Vec<ReplayEntry> = replay.iter_validation().copied().collect();
        self.cross_entropy_entries(&entries)
    }

    /// Model CE over chronological entries grouped into `<= T` same-segment chunks.
    #[must_use]
    pub fn cross_entropy_entries(&self, entries: &[ReplayEntry]) -> Option<f32> {
        if entries.is_empty() {
            return None;
        }
        let mut chunks: Vec<Vec<ReplayEntry>> = Vec::new();
        let mut current: Vec<ReplayEntry> = Vec::with_capacity(BPTT_LEN);
        let mut current_segment: Option<u32> = None;
        for entry in entries {
            if !evaluation_valid(entry) {
                continue;
            }
            if !current.is_empty()
                && (Some(entry.segment) != current_segment || current.len() == BPTT_LEN)
            {
                chunks.push(std::mem::take(&mut current));
            }
            current_segment = Some(entry.segment);
            current.push(*entry);
        }
        if !current.is_empty() {
            chunks.push(current);
        }
        let mut total = 0.0_f32;
        let mut n_total = 0usize;
        for chunk in chunks {
            let len = chunk.len();
            let mut feats = [[0u8; FEATURE_FIELDS]; BPTT_LEN];
            let mut masks = [[false; MODEL_VOCAB]; BPTT_LEN];
            let mut targets = [0u8; BPTT_LEN];
            let mut valid = [false; BPTT_LEN];
            let mut n = 0usize;
            for (t, entry) in chunk.iter().enumerate().take(len) {
                feats[t] = entry.feats;
                masks[t] = mask_to_bools(entry.mask);
                targets[t] = entry.target;
                valid[t] = entry.is_valid();
                if valid[t] {
                    n += 1;
                }
            }
            if n == 0 {
                continue;
            }
            let Ok((mean_ce, _)) = self.model.eval_sequence(
                &feats[..len],
                &masks[..len],
                &targets[..len],
                &valid[..len],
            ) else {
                return Some(f32::NAN);
            };
            total += mean_ce * (n as f32);
            n_total += n;
        }
        if n_total == 0 {
            None
        } else {
            Some(total / (n_total as f32))
        }
    }
}

/// Whether a replay entry can contribute a finite masked CE: its target must be a known command
/// present in a candidate mask of at most [`MAX_CANDIDATES`] slots.
pub(crate) fn evaluation_valid(entry: &ReplayEntry) -> bool {
    entry.is_valid() && mask_slots(entry.mask).len() <= MAX_CANDIDATES
}

fn validation_baseline_ce(
    replay: &ReplayBuffer,
    baseline_ce: &dyn Fn(&ReplayEntry) -> f32,
) -> Option<f32> {
    let mut total = 0.0_f32;
    let mut n = 0usize;
    for entry in replay.iter_validation() {
        if !evaluation_valid(entry) {
            continue;
        }
        total += baseline_ce(entry);
        n += 1;
    }
    (n > 0).then(|| total / (n as f32))
}

pub(crate) fn masked_logit_ce(scores: &[f32; MODEL_VOCAB], mask: u64, target: u8) -> f32 {
    let ti = usize::from(target);
    if ti >= MODEL_VOCAB || (mask >> ti) & 1 == 0 {
        return f32::NAN;
    }
    let mut max = f32::NEG_INFINITY;
    let mut any = false;
    for (v, score) in scores.iter().enumerate().take(MODEL_VOCAB) {
        if (mask >> v) & 1 != 0 {
            let s = *score;
            if !any || s > max {
                max = s;
                any = true;
            }
        }
    }
    if !any {
        return f32::NAN;
    }
    let mut sum = 0.0_f32;
    for (v, score) in scores.iter().enumerate().take(MODEL_VOCAB) {
        if (mask >> v) & 1 != 0 {
            sum += exp_portable(*score - max);
        }
    }
    ln_det(sum) - (scores[ti] - max)
}

/// Heuristic baseline CE from precomputed scores (milli) aligned with mask slots ascending.
#[must_use]
pub fn ce_from_milli_scores(entry: &ReplayEntry, scores_milli: &[i32]) -> f32 {
    let slots = mask_slots(entry.mask);
    if slots.len() != scores_milli.len() || slots.len() > MAX_CANDIDATES {
        return f32::NAN;
    }
    let mut scores = [0.0_f32; MODEL_VOCAB];
    for (slot, milli) in slots.iter().zip(scores_milli) {
        scores[usize::from(*slot)] = (*milli as f32) / 1000.0_f32;
    }
    masked_logit_ce(&scores, entry.mask, entry.target)
}

/// Static-prior baseline CE for an entry (heuristics off or tests).
#[must_use]
pub fn prior_baseline_ce(entry: &ReplayEntry) -> f32 {
    let slots = mask_slots(entry.mask);
    if slots.len() > MAX_CANDIDATES {
        return f32::NAN;
    }
    let mut scores = [0.0_f32; MODEL_VOCAB];
    for (index, slot) in slots.iter().enumerate() {
        let prior = (crate::heuristics::PRIOR_MILLI
            - crate::heuristics::PRIOR_STEP_MILLI * i32::try_from(index).unwrap_or(0))
        .max(0);
        scores[usize::from(*slot)] = (prior as f32) / 1000.0_f32;
    }
    masked_logit_ce(&scores, entry.mask, entry.target)
}

/// Build a replay entry from a numeric target command and candidate commands (tests/corpus).
///
/// # Errors
/// Returns [`ExpError`] when the candidate set exceeds 16.
pub fn replay_entry_from_commands(
    feats: FeatureIndices,
    target_command: u16,
    candidates: &[u16],
    outcome: u8,
    segment: u32,
    step: u32,
) -> Result<ReplayEntry, ExpError> {
    let target = slot_of_command(target_command);
    let mask = candidate_mask(candidates)?;
    ReplayEntry::from_parts(feats, target, outcome_weight(outcome), mask, segment, step)
}
