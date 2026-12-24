// SPDX-License-Identifier: GPL-3.0-or-later
//! Single supervised experience worker (ADR-0039 §4.2–§4.4): drains the bounded event ring,
//! applies `exp.heur.v1` aggregates, feeds the RAM-only replay of the `gru.v1` model, trains in
//! bounded preemptible slices with a validation guard/rollback, publishes immutable policy
//! snapshots, loads/saves private checkpoints under deadlines and deletes them on reset.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gorca_config::ContextName;
#[cfg(test)]
use gorca_exp::write_checkpoint_file;
use gorca_exp::{
    BatchJob, CmdCode, DEFAULT_SEED, ExpCheckpoint, ExpError, ExperienceMapBuild,
    ExperienceMapSample, ExperienceMapState, GruConfig, HeuristicStore, ModelState, ModelTrainer,
    PurgeReport, ReplayBuffer, ReplayEntry, TrainOutcome, build_experience_map,
    ce_from_milli_scores, command_of_slot, context_from_entry, decode_exp_any, encode_exp_v1,
    encode_exp_v2_with_map, mask_slots, prior_baseline_ce, purge_all_checkpoints,
    purge_checkpoint_file, read_checkpoint_file, write_checkpoint_file_guarded,
};
use gorca_layer::{DegradeCode, ExpCheckpointMeta, LayerEvent, LayerState, ModeCode};
use gorca_map::ArithmeticProfile;
use gorca_rt::{CancellationToken, mpsc};

use super::runtime::{
    CHECKPOINT_IO_DEADLINE, CHECKPOINT_SAVE_INTERVAL, EXPERIENCE_QUEUE, ExperienceRequest,
    ExperienceRuntime, ExperienceShared, LAYER_EXPERIENCE_HEURISTICS, LAYER_EXPERIENCE_MODEL,
    LAYER_MAP_EXPERIENCE, MODEL_TRAIN_EVENTS, MODEL_TRAIN_IDLE, MODEL_TRAIN_SLICE, ResetOutcome,
    current_day,
};
use crate::map::{MAP_BUILD_DEADLINE, MAP_UPDATE_DEADLINE};

enum LoadOutcome {
    Missing,
    Loaded {
        meta: Box<ExpCheckpointMeta>,
        store: Box<HeuristicStore>,
        model: Option<ModelState>,
        map: Option<Box<ExperienceMapState>>,
        bytes: u64,
        recovered_corrupt: bool,
    },
    Failed(DegradeCode),
}

enum DiskLoad {
    Missing,
    Loaded {
        meta: Box<ExpCheckpointMeta>,
        store: Box<HeuristicStore>,
        model: Option<ModelState>,
        map: Option<Box<ExperienceMapState>>,
        bytes: u64,
        recovered_corrupt: bool,
    },
}

/// Supervise the worker under one task owner: a panic is isolated, the layers degrade to their
/// last ready generation (or baseline), and the worker is restarted with bounded backoff until
/// the cancellation token fires.
pub async fn run_worker_supervised(
    runtime: ExperienceRuntime,
    rx: mpsc::Receiver<ExperienceRequest>,
    token: CancellationToken,
) {
    run_supervised(runtime.shared(), rx, token).await;
}

async fn run_supervised(
    shared: Arc<ExperienceShared>,
    mut rx: mpsc::Receiver<ExperienceRequest>,
    token: CancellationToken,
) {
    loop {
        if token.is_cancelled() {
            return;
        }
        let child_token = token.child_token();
        let child_shared = Arc::clone(&shared);
        let mut child = tokio::spawn(async move {
            run_worker(child_shared, rx, child_token).await;
        });
        let outcome = tokio::select! {
            biased;
            () = token.cancelled() => {
                child.abort();
                let _ = child.await;
                return;
            }
            outcome = &mut child => outcome,
        };
        if token.is_cancelled() {
            return;
        }
        let runtime = ExperienceRuntime::from_shared(Arc::clone(&shared));
        runtime.transition(
            LAYER_EXPERIENCE_HEURISTICS,
            LayerEvent::Fault {
                reason: DegradeCode::Unavailable,
            },
        );
        runtime.transition(
            LAYER_EXPERIENCE_MODEL,
            LayerEvent::Fault {
                reason: DegradeCode::Unavailable,
            },
        );
        tracing::error!(
            panicked = outcome.is_err(),
            "experience worker fault; restarting"
        );
        let (tx, new_rx) = mpsc::channel(EXPERIENCE_QUEUE);
        runtime.install_sender(Some(tx));
        rx = new_rx;
        tokio::select! {
            () = token.cancelled() => return,
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

struct ModelWorker {
    trainer: ModelTrainer,
    replay: ReplayBuffer,
    pending: Option<BatchJob>,
    events_since_train: u64,
    last_event: Option<Instant>,
    force_train: bool,
    last_scope: Option<u64>,
    segment: u32,
    step: u32,
    last_outcome: Option<u8>,
    job_snapshot: Option<ModelState>,
}

impl ModelWorker {
    fn new(trainer: ModelTrainer) -> Self {
        Self {
            trainer,
            replay: ReplayBuffer::new(),
            pending: None,
            events_since_train: 0,
            last_event: None,
            force_train: false,
            last_scope: None,
            segment: 0,
            step: 0,
            last_outcome: None,
            job_snapshot: None,
        }
    }

    fn should_train(&self) -> bool {
        if self.trainer.is_disabled() || !self.replay.has_sequence() {
            return false;
        }
        self.force_train
            || self.events_since_train >= MODEL_TRAIN_EVENTS
            || self
                .last_event
                .is_some_and(|at| at.elapsed() >= MODEL_TRAIN_IDLE)
    }

    fn idle_deadline(&self) -> Option<Instant> {
        if self.pending.is_some()
            || self.trainer.is_disabled()
            || !self.replay.has_sequence()
            || self.events_since_train == 0
        {
            return None;
        }
        self.last_event.map(|at| at + MODEL_TRAIN_IDLE)
    }

    fn reset(&mut self) {
        if let Ok(trainer) = ModelTrainer::new(GruConfig::default(), DEFAULT_SEED) {
            *self = Self::new(trainer);
        } else {
            self.replay.clear();
            self.pending = None;
            self.events_since_train = 0;
            self.last_event = None;
            self.force_train = false;
        }
    }
}

const MAP_REPLAY_BYTES: usize = gorca_exp::EXP_MAP_MAX_ITEMS * gorca_exp::REPLAY_ENTRY_BYTES;

/// RAM-only experience-map sample buffer and last published state (never persisted as events).
struct MapWorker {
    state: Option<Arc<ExperienceMapState>>,
    replay: ReplayBuffer,
    last_scope: Option<u64>,
    segment: u32,
    step: u32,
    last_outcome: Option<u8>,
    events_since_build: u64,
    last_event: Option<Instant>,
    force_build: bool,
    generation: u64,
}

impl MapWorker {
    fn new(state: Option<Arc<ExperienceMapState>>, generation: u64) -> Self {
        Self {
            state,
            replay: ReplayBuffer::with_capacity_bytes(MAP_REPLAY_BYTES),
            last_scope: None,
            segment: 0,
            step: 0,
            last_outcome: None,
            events_since_build: 0,
            last_event: None,
            force_build: false,
            generation,
        }
    }

    fn reset(&mut self) {
        let generation = self.generation.saturating_add(1).max(1);
        *self = Self::new(None, generation);
    }

    fn should_build(&self) -> bool {
        if self.replay.is_empty() {
            return false;
        }
        self.force_build
            || self.events_since_build >= MODEL_TRAIN_EVENTS
            || self
                .last_event
                .is_some_and(|at| at.elapsed() >= MODEL_TRAIN_IDLE)
    }

    fn idle_deadline(&self) -> Option<Instant> {
        if self.replay.is_empty() || self.events_since_build == 0 {
            return None;
        }
        self.last_event.map(|at| at + MODEL_TRAIN_IDLE)
    }
}

enum MapBuildFailure {
    Timeout,
    Panic,
    Error(String),
}

impl std::fmt::Debug for MapBuildFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MapBuildFailure::Timeout => f.write_str("timeout"),
            MapBuildFailure::Panic => f.write_str("panic"),
            MapBuildFailure::Error(error) => f.debug_tuple("error").field(error).finish(),
        }
    }
}

struct Worker {
    shared: Arc<ExperienceShared>,
    runtime: ExperienceRuntime,
    store: HeuristicStore,
    seen_dropped: u64,
    generation: u64,
    persist_ok: bool,
    dirty: bool,
    last_save: Instant,
    model: Option<ModelWorker>,
    map: Option<MapWorker>,
    rx_open: bool,
}

impl Worker {
    fn new(shared: Arc<ExperienceShared>, runtime: ExperienceRuntime) -> Self {
        let store = initial_store(&shared, &runtime);
        let persist_ok = *lock_persist(&shared);
        let map = shared.map.then(|| MapWorker::new(None, 0));
        Self {
            shared,
            runtime,
            store,
            seen_dropped: 0,
            generation: 0,
            persist_ok,
            dirty: false,
            last_save: Instant::now(),
            model: None,
            map,
            rx_open: true,
        }
    }

    fn ring_dropped(&self) -> u64 {
        ring_dropped(&self.shared)
    }

    fn model_layer_serving(&self) -> bool {
        self.runtime
            .layer_state(LAYER_EXPERIENCE_MODEL)
            .is_some_and(LayerState::is_serving)
    }

    fn map_layer_accepting(&self) -> bool {
        matches!(
            self.runtime.layer_state(LAYER_MAP_EXPERIENCE),
            Some(
                LayerState::Starting
                    | LayerState::Ready { .. }
                    | LayerState::Degraded { .. }
                    | LayerState::Failed { .. }
            )
        )
    }

    fn publish_model_current(&self) {
        if !self.shared.model {
            return;
        }
        let policy = self
            .model
            .as_ref()
            .filter(|mw| !mw.trainer.is_disabled())
            .and_then(|mw| mw.trainer.policy().ok());
        publish_model(&self.shared, policy);
    }

    async fn startup(&mut self) {
        let heur_state = self.runtime.layer_state(LAYER_EXPERIENCE_HEURISTICS);
        let model_state = self.runtime.layer_state(LAYER_EXPERIENCE_MODEL);
        let map_state = self.runtime.layer_state(LAYER_MAP_EXPERIENCE);
        let first_start = matches!(heur_state, Some(LayerState::Starting))
            || matches!(model_state, Some(LayerState::Starting))
            || matches!(map_state, Some(LayerState::Starting));
        if first_start {
            let load = load_checkpoint(&self.shared).await;
            match load {
                LoadOutcome::Missing => {
                    self.generation = 1;
                    if self.shared.heuristics
                        && matches!(
                            self.runtime.layer_state(LAYER_EXPERIENCE_HEURISTICS),
                            Some(LayerState::Starting)
                        )
                    {
                        self.runtime.transition(
                            LAYER_EXPERIENCE_HEURISTICS,
                            LayerEvent::InitReady { generation: 1 },
                        );
                    }
                    if self.shared.model
                        && matches!(
                            self.runtime.layer_state(LAYER_EXPERIENCE_MODEL),
                            Some(LayerState::Starting)
                        )
                    {
                        self.model = fresh_model_worker();
                        self.publish_model_current();
                        self.runtime.transition(
                            LAYER_EXPERIENCE_MODEL,
                            LayerEvent::InitReady { generation: 1 },
                        );
                    }
                }
                LoadOutcome::Loaded {
                    meta,
                    store: loaded,
                    model,
                    map: loaded_map,
                    bytes,
                    recovered_corrupt,
                } => {
                    if meta.scope == self.shared.scope {
                        self.store = *loaded;
                        self.generation = 1;
                        self.shared
                            .counters
                            .checkpoint_loads
                            .fetch_add(1, Ordering::Relaxed);
                        self.shared
                            .counters
                            .checkpoint_bytes
                            .fetch_add(bytes, Ordering::Relaxed);
                        if recovered_corrupt {
                            self.shared
                                .counters
                                .checkpoint_failures
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        if self.shared.heuristics {
                            publish(&self.shared, &self.store);
                            self.runtime.transition(
                                LAYER_EXPERIENCE_HEURISTICS,
                                LayerEvent::InitReady {
                                    generation: self.generation,
                                },
                            );
                        }
                        if self.shared.map {
                            let state = loaded_map.map(|boxed| Arc::new(*boxed));
                            let has_state = state.is_some();
                            if let Some(mw) = self.map.as_mut() {
                                mw.state.clone_from(&state);
                                if has_state {
                                    mw.generation = self.generation.max(1);
                                }
                            }
                            if let Some(state) = state {
                                self.runtime.publish_map_snapshot(
                                    Arc::clone(&state),
                                    self.generation.max(1),
                                );
                            } else if matches!(
                                self.runtime.layer_state(LAYER_MAP_EXPERIENCE),
                                Some(LayerState::Starting)
                            ) {
                                // A v1/v2 checkpoint without a map starts empty and builds from
                                // subsequent events.
                                self.runtime
                                    .experience_map_layer_fallback(self.generation.max(1));
                            }
                        }
                        if self.shared.model {
                            let migrated_from_v1 = model.is_none();
                            if migrated_from_v1 {
                                // Persist the pure v1->v2 migration on the next save.
                                self.dirty = true;
                            }
                            let trainer = match model {
                                Some(state) => ModelTrainer::from_state(state),
                                None => ModelTrainer::new(GruConfig::default(), DEFAULT_SEED),
                            };
                            if let Ok(trainer) = trainer {
                                self.model = Some(ModelWorker::new(trainer));
                                self.publish_model_current();
                                self.runtime.transition(
                                    LAYER_EXPERIENCE_MODEL,
                                    LayerEvent::InitReady {
                                        generation: self.generation,
                                    },
                                );
                            } else {
                                self.shared
                                    .counters
                                    .checkpoint_failures
                                    .fetch_add(1, Ordering::Relaxed);
                                self.persist_ok = false;
                                set_persist(&self.shared, false);
                                self.runtime.transition(
                                    LAYER_EXPERIENCE_MODEL,
                                    LayerEvent::InitFailed {
                                        reason: DegradeCode::CheckpointCorrupt,
                                    },
                                );
                            }
                        }
                    } else {
                        self.handle_startup_failure(DegradeCode::CheckpointCorrupt);
                    }
                }
                LoadOutcome::Failed(reason) => {
                    self.handle_startup_failure(reason);
                }
            }
        } else {
            // Worker restart inside the same process: recover serving generations and keep the
            // last published in-memory snapshots.
            if self.shared.heuristics
                && let Some(LayerState::Degraded {
                    serving: Some(old), ..
                }) = self.runtime.layer_state(LAYER_EXPERIENCE_HEURISTICS)
            {
                self.generation = old.saturating_add(1);
                self.runtime.transition(
                    LAYER_EXPERIENCE_HEURISTICS,
                    LayerEvent::RecoverReady {
                        generation: self.generation,
                    },
                );
            }
            if self.shared.map
                && let Some(snapshot) = self.runtime.map_snapshot()
                && let Some(mw) = self.map.as_mut()
            {
                mw.state = Some(Arc::clone(&snapshot.state));
                mw.generation = snapshot.generation.max(1);
                match self.runtime.layer_state(LAYER_MAP_EXPERIENCE) {
                    Some(LayerState::Degraded { .. }) => {
                        self.runtime.transition(
                            LAYER_MAP_EXPERIENCE,
                            LayerEvent::RecoverReady {
                                generation: mw.generation,
                            },
                        );
                    }
                    Some(LayerState::Starting) => {
                        self.runtime.transition(
                            LAYER_MAP_EXPERIENCE,
                            LayerEvent::InitReady {
                                generation: mw.generation,
                            },
                        );
                    }
                    _ => {}
                }
            }
            if self.shared.model {
                let trainer = self
                    .runtime
                    .model_snapshot()
                    .and_then(|policy| trainer_from_policy(&policy))
                    .or_else(|| ModelTrainer::new(GruConfig::default(), DEFAULT_SEED).ok());
                if let Some(trainer) = trainer {
                    self.model = Some(ModelWorker::new(trainer));
                }
                match self.runtime.layer_state(LAYER_EXPERIENCE_MODEL) {
                    Some(LayerState::Degraded {
                        serving: Some(old), ..
                    }) => {
                        self.generation = self.generation.max(old.saturating_add(1));
                        self.runtime.transition(
                            LAYER_EXPERIENCE_MODEL,
                            LayerEvent::RecoverReady {
                                generation: self.generation.max(old.saturating_add(1)),
                            },
                        );
                        self.publish_model_current();
                    }
                    Some(LayerState::Starting) => {
                        self.generation = self.generation.max(1);
                        self.runtime.transition(
                            LAYER_EXPERIENCE_MODEL,
                            LayerEvent::InitReady {
                                generation: self.generation,
                            },
                        );
                        self.publish_model_current();
                    }
                    Some(
                        LayerState::Degraded { serving: None, .. }
                        | LayerState::Failed { .. }
                        | LayerState::Stopped
                        | LayerState::Disabled
                        | LayerState::Ready { .. },
                    )
                    | None => {}
                }
            }
        }
    }

    fn handle_startup_failure(&mut self, reason: DegradeCode) {
        self.shared
            .counters
            .checkpoint_failures
            .fetch_add(1, Ordering::Relaxed);
        self.persist_ok = false;
        set_persist(&self.shared, false);
        if self.shared.heuristics {
            self.runtime.transition(
                LAYER_EXPERIENCE_HEURISTICS,
                LayerEvent::InitFailed { reason },
            );
        }
        if self.shared.model {
            self.runtime
                .transition(LAYER_EXPERIENCE_MODEL, LayerEvent::InitFailed { reason });
            publish_model(&self.shared, None);
            self.model = None;
        }
        if self.shared.map {
            self.runtime
                .transition(LAYER_MAP_EXPERIENCE, LayerEvent::InitFailed { reason });
            self.runtime.clear_map_snapshot();
        }
    }

    fn drain_events(&mut self) -> bool {
        let Some(ring) = &self.shared.ring else {
            return false;
        };
        let (events, dropped_now) = {
            let mut ring = ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let events = ring.take_all();
            (events, ring.dropped_total())
        };
        let delta = dropped_now.saturating_sub(self.seen_dropped);
        self.seen_dropped = dropped_now;
        if delta > 0 {
            self.store.add_dropped(delta);
        }
        if events.is_empty() {
            return false;
        }
        let mut heur_applied = false;
        let mut model_pushed = 0usize;
        let mut map_pushed = 0usize;
        let model_accepting = self.shared.model
            && self.model_layer_serving()
            && self
                .model
                .as_ref()
                .is_some_and(|mw| !mw.trainer.is_disabled());
        let map_accepting = self.shared.map && self.map_layer_accepting();
        for event in events {
            if self.shared.heuristics {
                if self.store.apply_event(&event).is_err() {
                    self.shared
                        .counters
                        .events_dropped
                        .fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                heur_applied = true;
                self.shared
                    .counters
                    .heuristic_updates
                    .fetch_add(1, Ordering::Relaxed);
            }
            if model_accepting {
                let candidates = candidates_for_event(&event);
                let mut accepted = false;
                if let Some(mw) = self.model.as_mut() {
                    if mw.last_scope != Some(event.scope.0) {
                        mw.last_scope = Some(event.scope.0);
                        mw.segment = mw.segment.saturating_add(1);
                        mw.step = 0;
                        mw.last_outcome = None;
                    }
                    let prev_outcome = mw.last_outcome;
                    let step = mw.step;
                    mw.step = mw.step.saturating_add(1);
                    if let Ok(entry) = ReplayEntry::from_event_at(
                        &event,
                        &candidates,
                        prev_outcome,
                        mw.segment,
                        step,
                    ) && entry.is_valid()
                        && mw.replay.push(entry)
                    {
                        mw.trainer.note_observations(1);
                        mw.events_since_train = mw.events_since_train.saturating_add(1);
                        mw.last_event = Some(Instant::now());
                        mw.last_outcome = Some(event.outcome);
                        accepted = true;
                    }
                }
                if accepted {
                    model_pushed += 1;
                } else {
                    self.shared
                        .counters
                        .events_dropped
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
            if map_accepting && self.record_map_event(&event) {
                map_pushed += 1;
            }
        }
        if heur_applied {
            publish(&self.shared, &self.store);
        }
        heur_applied || model_pushed > 0 || map_pushed > 0
    }

    fn record_map_event(&mut self, event: &gorca_layer::ExpEvent) -> bool {
        let candidates = candidates_for_event(event);
        let Some(mw) = self.map.as_mut() else {
            return false;
        };
        if mw.last_scope != Some(event.scope.0) {
            mw.last_scope = Some(event.scope.0);
            mw.segment = mw.segment.saturating_add(1);
            mw.step = 0;
            mw.last_outcome = None;
        }
        let prev_outcome = mw.last_outcome;
        let step = mw.step;
        mw.step = mw.step.saturating_add(1);
        let Ok(entry) =
            ReplayEntry::from_event_at(event, &candidates, prev_outcome, mw.segment, step)
        else {
            return false;
        };
        if !entry.is_valid() || !mw.replay.push(entry) {
            return false;
        }
        mw.events_since_build = mw.events_since_build.saturating_add(1);
        mw.last_event = Some(Instant::now());
        mw.last_outcome = Some(event.outcome);
        true
    }

    async fn rebuild_experience_map(&mut self, token: &CancellationToken) {
        let Some(mw) = self.map.as_mut() else {
            return;
        };
        let samples: Vec<ExperienceMapSample> = mw
            .replay
            .entries()
            .iter()
            .map(ExperienceMapSample::from_replay)
            .collect();
        let updating = mw.state.is_some();
        let generation_before = mw.generation;
        mw.events_since_build = 0;
        mw.last_event = None;
        mw.force_build = false;
        if samples.is_empty() {
            return;
        }
        let deadline = if updating {
            MAP_UPDATE_DEADLINE
        } else {
            MAP_BUILD_DEADLINE
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_build = Arc::clone(&cancel);
        let join = tokio::task::spawn_blocking(move || {
            build_experience_map(
                &samples,
                ArithmeticProfile::Runtime,
                Some(cancel_build.as_ref()),
            )
        });
        let result = tokio::select! {
            biased;
            () = token.cancelled() => {
                cancel.store(true, Ordering::Release);
                return;
            }
            result = tokio::time::timeout(deadline, join) => result,
        };
        let outcome = match result {
            Ok(Ok(Ok(build))) => Ok(build),
            Ok(Ok(Err(error))) => Err(MapBuildFailure::Error(error.to_string())),
            Ok(Err(_)) => Err(MapBuildFailure::Panic),
            Err(_) => {
                cancel.store(true, Ordering::Release);
                Err(MapBuildFailure::Timeout)
            }
        };
        if token.is_cancelled() {
            return;
        }
        let Some(mw) = self.map.as_mut() else {
            return;
        };
        match outcome {
            Ok(ExperienceMapBuild::Ready(state)) => {
                if let Err(error) = state.validate() {
                    tracing::warn!(%error, "experience map build produced invalid state");
                    self.runtime.note_map_failure();
                    self.runtime
                        .experience_map_layer_failed(DegradeCode::Unavailable);
                    return;
                }
                let bytes = state
                    .encode_section()
                    .map_or(0, |section| u64::try_from(section.len()).unwrap_or(0));
                let generation = generation_before.saturating_add(1).max(1);
                let state = Arc::new(*state);
                mw.state = Some(Arc::clone(&state));
                mw.generation = generation;
                self.runtime
                    .publish_map_snapshot(Arc::clone(&state), generation);
                if updating {
                    self.runtime.note_map_update();
                } else {
                    self.runtime.note_map_build();
                }
                self.runtime.note_map_bytes(bytes);
                self.dirty = true;
            }
            Ok(ExperienceMapBuild::Fallback(_fallback)) => {
                let generation = generation_before.saturating_add(1).max(1);
                mw.state = None;
                mw.generation = generation;
                self.runtime.experience_map_layer_fallback(generation);
                self.dirty = true;
            }
            Err(failure) => {
                tracing::warn!(failure = ?failure, "experience map build failed");
                self.runtime.note_map_failure();
                if matches!(failure, MapBuildFailure::Timeout) {
                    self.runtime
                        .experience_map_layer_failed(DegradeCode::Timeout);
                } else {
                    self.runtime
                        .experience_map_layer_failed(DegradeCode::Unavailable);
                }
            }
        }
    }

    fn try_begin_training(&mut self) -> bool {
        if !self.model_layer_serving() {
            return false;
        }
        let Some(mw) = self.model.as_mut() else {
            return false;
        };
        if mw.pending.is_some() || !mw.should_train() {
            return false;
        }
        let snapshot = mw.trainer.state();
        if let Some(job) = mw.trainer.begin_batch(&mw.replay) {
            mw.job_snapshot = Some(snapshot);
            mw.pending = Some(job);
            mw.events_since_train = 0;
            mw.last_event = None;
            mw.force_train = false;
            true
        } else {
            mw.force_train = false;
            false
        }
    }

    async fn drive_training_slice(&mut self, token: &CancellationToken) {
        let start = Instant::now();
        loop {
            if token.is_cancelled() {
                if let Some(mw) = self.model.as_mut() {
                    mw.pending = None;
                    if let Some(snapshot) = mw.job_snapshot.take() {
                        mw.trainer.restore_unfinished(&snapshot);
                    }
                }
                return;
            }
            if self.pending_reset_pending() || self.ring_pending_len() > 0 {
                return;
            }
            let done = {
                let Some(mw) = self.model.as_mut() else {
                    return;
                };
                let ModelWorker {
                    trainer,
                    replay,
                    pending,
                    job_snapshot,
                    ..
                } = mw;
                let Some(job) = pending.as_mut() else {
                    return;
                };
                if job.is_done() {
                    true
                } else {
                    let progressed = trainer.process_job(replay, job, 1);
                    if progressed == 0 {
                        *pending = None;
                        if let Some(snapshot) = job_snapshot.take() {
                            trainer.restore_unfinished(&snapshot);
                        }
                        return;
                    }
                    job.is_done()
                }
            };
            if done {
                break;
            }
            if start.elapsed() >= MODEL_TRAIN_SLICE {
                tokio::task::yield_now().await;
                return;
            }
        }
        // Finish: apply Adam update + validation guard with the heuristic/prior baseline.
        let heuristics_on = self.shared.heuristics;
        let shared = Arc::clone(&self.shared);
        let runtime = self.runtime.clone();
        let store = &self.store;
        let Some(mw) = self.model.as_mut() else {
            return;
        };
        let Some(job) = mw.pending.take() else {
            return;
        };
        mw.job_snapshot = None;
        #[cfg(test)]
        if self.shared.model_fault.swap(0, Ordering::Relaxed) == 1 {
            mw.trainer.poison_weights();
        }
        let outcome = mw.trainer.finish_batch(&mw.replay, job, &|entry| {
            baseline_ce(entry, heuristics_on, store)
        });
        match outcome {
            TrainOutcome::Applied { .. } => {
                shared.counters.model_steps.fetch_add(1, Ordering::Relaxed);
                mw.last_event = None;
                if let Ok(policy) = mw.trainer.policy() {
                    publish_model(&shared, Some(policy));
                }
                self.dirty = true;
            }
            TrainOutcome::Diverged(reason) => {
                shared
                    .counters
                    .model_rollbacks
                    .fetch_add(1, Ordering::Relaxed);
                publish_model(&shared, None);
                mw.replay.clear();
                mw.pending = None;
                mw.job_snapshot = None;
                mw.events_since_train = 0;
                mw.last_event = None;
                mw.force_train = false;
                if reason == gorca_exp::Divergence::ValidationWorse {
                    tracing::warn!("experience model validation worse than baseline; rolled back");
                } else {
                    tracing::warn!("experience model diverged; rolled back");
                }
                let event = match runtime.layer_state(LAYER_EXPERIENCE_MODEL) {
                    Some(LayerState::Starting) => LayerEvent::InitFailed {
                        reason: DegradeCode::ModelDiverged,
                    },
                    Some(LayerState::Ready { .. }) => LayerEvent::Fault {
                        reason: DegradeCode::ModelDiverged,
                    },
                    Some(LayerState::Degraded { .. }) => LayerEvent::RetryFailed {
                        reason: DegradeCode::ModelDiverged,
                    },
                    _ => LayerEvent::Disable,
                };
                runtime.transition(LAYER_EXPERIENCE_MODEL, event);
                self.dirty = true;
            }
            TrainOutcome::NoData => {}
        }
    }

    async fn save_checkpoint(&mut self) -> bool {
        let Some(dir) = self.shared.state_dir.clone() else {
            return false;
        };
        let store = self.store.clone();
        let scope = self.shared.scope;
        let model_state = if self.shared.model {
            self.model.as_ref().map(|mw| mw.trainer.state())
        } else {
            None
        };
        let map_state = if self.shared.map {
            self.map.as_ref().and_then(|mw| mw.state.clone())
        } else {
            None
        };
        let gate = Arc::clone(&self.shared.checkpoint_gate);
        let token = gate.begin_save();
        let writer_gate = Arc::clone(&gate);
        #[cfg(test)]
        let delay_ms = self.shared.checkpoint_delay_ms.load(Ordering::Relaxed);
        let join = tokio::task::spawn_blocking(move || -> Result<u64, ExpError> {
            #[cfg(test)]
            if delay_ms > 0 {
                // Deliberately slow the blocking checkpoint writer to exercise timeout/reset
                // cancellation; this runs on the blocking pool, never the Reader lane.
                #[allow(clippy::disallowed_methods)]
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            let bytes = match (model_state, map_state) {
                (Some(state), map) => encode_exp_v2_with_map(&store, &state, map.as_deref())?,
                (None, Some(map)) => {
                    let state = ModelState::fresh(GruConfig::default(), DEFAULT_SEED)?;
                    encode_exp_v2_with_map(&store, &state, Some(&*map))?
                }
                (None, None) => encode_exp_v1(&store)?,
            };
            let len = u64::try_from(bytes.len()).unwrap_or(0);
            write_checkpoint_file_guarded(&dir, scope, &bytes, &writer_gate, token)?;
            Ok(len)
        });
        match tokio::time::timeout(CHECKPOINT_IO_DEADLINE, join).await {
            Ok(Ok(Ok(len))) => {
                self.shared
                    .counters
                    .checkpoint_saves
                    .fetch_add(1, Ordering::Relaxed);
                self.shared
                    .counters
                    .checkpoint_bytes
                    .fetch_add(len, Ordering::Relaxed);
                true
            }
            // A cancelled token (timeout/reset/newer save) or any I/O/encoding error.
            Ok(Ok(Err(_))) => {
                self.shared
                    .counters
                    .checkpoint_failures
                    .fetch_add(1, Ordering::Relaxed);
                false
            }
            Ok(Err(_)) => {
                gate.cancel(token);
                self.shared
                    .counters
                    .checkpoint_failures
                    .fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(_) => {
                // The blocking writer cannot be aborted once started; invalidate its token so a
                // late fsync can never rotate or rename stale bytes over a reset or newer save.
                gate.cancel(token);
                self.shared
                    .counters
                    .checkpoint_failures
                    .fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    async fn do_reset(&mut self, all: bool) {
        // Invalidate in-flight writers before touching memory or files: reset bumps the gate
        // epoch and waits for any commit in progress, so only post-reset saves may publish.
        self.shared.checkpoint_gate.invalidate();
        self.store.reset(current_day());
        self.seen_dropped = self.ring_dropped();
        publish(&self.shared, &self.store);
        if self.shared.model && self.model.is_none() {
            self.model = fresh_model_worker();
        }
        if let Some(mw) = self.model.as_mut() {
            mw.reset();
            self.publish_model_current();
        }
        let has_dir = self.shared.state_dir.is_some();
        let outcome = if let Some(dir) = self.shared.state_dir.clone() {
            let scope = self.shared.scope;
            let join = tokio::task::spawn_blocking(move || -> PurgeReport {
                if all {
                    purge_all_checkpoints(&dir)
                } else {
                    purge_checkpoint_file(&dir, scope)
                }
            });
            match tokio::time::timeout(CHECKPOINT_IO_DEADLINE, join).await {
                Ok(Ok(report)) => reset_outcome(report),
                Ok(Err(_)) | Err(_) => ResetOutcome::Failed,
            }
        } else {
            ResetOutcome::Complete
        };
        let deleted = outcome == ResetOutcome::Complete;
        if !deleted {
            self.shared
                .counters
                .checkpoint_failures
                .fetch_add(1, Ordering::Relaxed);
        }
        self.persist_ok = deleted;
        set_persist(&self.shared, deleted);
        self.generation = self.generation.saturating_add(1).max(1);
        if self.shared.heuristics {
            self.runtime
                .transition(LAYER_EXPERIENCE_HEURISTICS, LayerEvent::Reset);
            self.runtime
                .transition(LAYER_EXPERIENCE_HEURISTICS, LayerEvent::Enable);
            if deleted {
                self.runtime.transition(
                    LAYER_EXPERIENCE_HEURISTICS,
                    LayerEvent::InitReady {
                        generation: self.generation,
                    },
                );
                if self.shared.policy.lock().is_ok_and(|p| p.is_some()) {
                    publish(&self.shared, &self.store);
                }
            } else {
                self.runtime.transition(
                    LAYER_EXPERIENCE_HEURISTICS,
                    LayerEvent::InitFailed {
                        reason: DegradeCode::Unavailable,
                    },
                );
            }
        }
        if self.shared.model {
            self.runtime
                .transition(LAYER_EXPERIENCE_MODEL, LayerEvent::Reset);
            self.runtime
                .transition(LAYER_EXPERIENCE_MODEL, LayerEvent::Enable);
            if deleted {
                self.runtime.transition(
                    LAYER_EXPERIENCE_MODEL,
                    LayerEvent::InitReady {
                        generation: self.generation,
                    },
                );
                self.publish_model_current();
            } else {
                self.runtime.transition(
                    LAYER_EXPERIENCE_MODEL,
                    LayerEvent::InitFailed {
                        reason: DegradeCode::Unavailable,
                    },
                );
                publish_model(&self.shared, None);
            }
        }
        if self.shared.map {
            if let Some(mw) = self.map.as_mut() {
                mw.reset();
                mw.generation = self.generation.max(1);
            }
            self.runtime.clear_map_snapshot();
            self.runtime
                .transition(LAYER_MAP_EXPERIENCE, LayerEvent::Reset);
            self.runtime
                .transition(LAYER_MAP_EXPERIENCE, LayerEvent::Enable);
            if deleted {
                self.runtime.experience_map_layer_fallback(self.generation);
            } else {
                self.runtime.transition(
                    LAYER_MAP_EXPERIENCE,
                    LayerEvent::InitFailed {
                        reason: DegradeCode::Unavailable,
                    },
                );
            }
        }
        if has_dir {
            notify_reset(&self.shared, all, outcome);
        }
        self.dirty = false;
        self.last_save = Instant::now();
    }

    async fn handle_request(&mut self, req: ExperienceRequest) {
        match req {
            ExperienceRequest::Reset { all } => {
                self.do_reset(all).await;
            }
            ExperienceRequest::Save => {
                if self.dirty && self.persist_ok && self.save_checkpoint().await {
                    self.dirty = false;
                }
                self.last_save = Instant::now();
            }
            ExperienceRequest::Train => {
                if let Some(mw) = self.model.as_mut()
                    && !mw.trainer.is_disabled()
                {
                    mw.force_train = true;
                }
                if let Some(mw) = self.map.as_mut() {
                    mw.force_build = true;
                }
            }
            ExperienceRequest::Barrier(ack) => {
                let pending = self.take_pending_reset();
                if let Some(all) = pending {
                    self.do_reset(all).await;
                }
                let _ = ack.send(());
            }
        }
    }

    fn take_pending_reset(&self) -> Option<bool> {
        self.shared
            .pending_reset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    fn pending_reset_pending(&self) -> bool {
        self.shared
            .pending_reset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn ring_pending_len(&self) -> usize {
        self.shared.ring.as_ref().map_or(0, |ring| {
            ring.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        })
    }

    fn next_train_deadline(&self) -> Option<tokio::time::Instant> {
        let mw = self.model.as_ref()?;
        if !self.model_layer_serving() {
            return None;
        }
        mw.idle_deadline().map(tokio::time::Instant::from_std)
    }

    fn next_map_deadline(&self) -> Option<tokio::time::Instant> {
        let mw = self.map.as_ref()?;
        if !self.map_layer_accepting() {
            return None;
        }
        mw.idle_deadline().map(tokio::time::Instant::from_std)
    }

    async fn run(mut self, mut rx: mpsc::Receiver<ExperienceRequest>, token: CancellationToken) {
        self.seen_dropped = self.ring_dropped();
        self.startup().await;

        loop {
            if token.is_cancelled() {
                break;
            }
            let pending_reset = self.take_pending_reset();
            if let Some(all) = pending_reset {
                self.do_reset(all).await;
                continue;
            }
            if self.ring_pending_len() > 0 {
                if self.drain_events() {
                    self.dirty = true;
                }
                continue;
            }
            if self.map.as_ref().is_some_and(MapWorker::should_build) {
                self.rebuild_experience_map(&token).await;
                continue;
            }
            if self.model.as_ref().is_some_and(|mw| mw.pending.is_some()) {
                self.drive_training_slice(&token).await;
                continue;
            }
            if self.try_begin_training() {
                continue;
            }
            let save_deadline =
                tokio::time::Instant::from_std(self.last_save + CHECKPOINT_SAVE_INTERVAL);
            let train_deadline = self.next_train_deadline();
            let map_deadline = self.next_map_deadline();
            let wake_deadline = [Some(save_deadline), train_deadline, map_deadline]
                .into_iter()
                .flatten()
                .min();
            let wake_sleep = async move {
                match wake_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let req = tokio::select! {
                biased;
                () = token.cancelled() => break,
                req = rx.recv(), if self.rx_open => req,
                () = self.shared.notify.notified() => None,
                () = wake_sleep => None,
            };
            if self.drain_events() {
                self.dirty = true;
            }
            if self.map.as_ref().is_some_and(MapWorker::should_build) {
                self.rebuild_experience_map(&token).await;
            }
            if let Some(req) = req {
                if rx.is_closed() {
                    self.rx_open = false;
                }
                self.handle_request(req).await;
            }
            if self.rx_open && rx.is_closed() {
                self.rx_open = false;
            }
            if Instant::now().saturating_duration_since(self.last_save) >= CHECKPOINT_SAVE_INTERVAL
            {
                if self.dirty && self.persist_ok && self.save_checkpoint().await {
                    self.dirty = false;
                }
                self.last_save = Instant::now();
            }
        }
        if self.dirty
            && self.persist_ok
            && (self.shared.heuristics || self.shared.model || self.shared.map)
        {
            let _ = self.save_checkpoint().await;
        }
    }
}

/// The worker loop itself. On cancellation it attempts one bounded final save when dirty.
async fn run_worker(
    shared: Arc<ExperienceShared>,
    rx: mpsc::Receiver<ExperienceRequest>,
    token: CancellationToken,
) {
    let runtime = ExperienceRuntime::from_shared(Arc::clone(&shared));
    Worker::new(shared, runtime).run(rx, token).await;
}

fn trainer_from_policy(policy: &gorca_exp::ModelPolicy) -> Option<ModelTrainer> {
    let mut state = policy.model().clone();
    state.observations = policy.observations();
    ModelTrainer::from_state(state).ok()
}

fn fresh_model_worker() -> Option<ModelWorker> {
    ModelTrainer::new(GruConfig::default(), DEFAULT_SEED)
        .ok()
        .map(ModelWorker::new)
}

fn baseline_ce(entry: &ReplayEntry, heuristics_on: bool, store: &HeuristicStore) -> f32 {
    if heuristics_on {
        let slots = mask_slots(entry.mask);
        let cmds: Vec<CmdCode> = slots.iter().map(|s| CmdCode(command_of_slot(*s))).collect();
        let mut ctx = context_from_entry(entry);
        ctx.day = current_day();
        let scores = store.candidate_scores_milli(&ctx, &cmds);
        ce_from_milli_scores(entry, &scores)
    } else {
        prior_baseline_ce(entry)
    }
}

fn candidates_for_event(event: &gorca_layer::ExpEvent) -> Vec<u16> {
    let context = match ModeCode::from_code(event.mode) {
        Some(ModeCode::Browse) => ContextName::Browse,
        Some(ModeCode::Review) => ContextName::Review,
        Some(ModeCode::Chooser | ModeCode::Prompt | ModeCode::Map) => ContextName::Global,
        Some(ModeCode::Focus) | None => ContextName::Focus,
    };
    super::commands::navigation_candidates_for_context(context)
}

fn initial_store(shared: &ExperienceShared, runtime: &ExperienceRuntime) -> HeuristicStore {
    if shared.heuristics
        && let Some(snapshot) = runtime.store_snapshot()
    {
        return (*snapshot).clone();
    }
    HeuristicStore::new(shared.scope, current_day())
}

fn ring_dropped(shared: &ExperienceShared) -> u64 {
    shared.ring.as_ref().map_or(0, |ring| {
        ring.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dropped_total()
    })
}

fn lock_persist(shared: &ExperienceShared) -> std::sync::MutexGuard<'_, bool> {
    shared
        .persist_ok
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn set_persist(shared: &ExperienceShared, ok: bool) {
    *lock_persist(shared) = ok;
}

fn publish(shared: &ExperienceShared, store: &HeuristicStore) {
    if !shared.heuristics {
        return;
    }
    *shared
        .policy
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(store.clone()));
}

fn publish_model(shared: &ExperienceShared, policy: Option<gorca_exp::ModelPolicy>) {
    if !shared.model {
        return;
    }
    *shared
        .model_policy
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = policy.map(Arc::new);
}

fn per_checkpoint_path(dir: &std::path::Path, scope: gorca_layer::HashedScopeKey) -> PathBuf {
    dir.join(format!("{}.exp", scope.file_component()))
}

type LoadedCheckpoint = (
    ExpCheckpointMeta,
    Box<HeuristicStore>,
    Option<ModelState>,
    Option<Box<ExperienceMapState>>,
    u64,
);

fn read_one_checkpoint(path: &std::path::Path) -> Result<Option<LoadedCheckpoint>, ExpError> {
    let bytes = match read_checkpoint_file(path) {
        Ok(b) => b,
        Err(ExpError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = u64::try_from(bytes.len()).unwrap_or(0);
    match decode_exp_any(&bytes)? {
        ExpCheckpoint::V1 { meta, store } => Ok(Some((*meta, Box::new(store), None, None, len))),
        ExpCheckpoint::V2 {
            meta,
            store,
            model,
            map,
        } => Ok(Some((
            *meta,
            Box::new(store),
            Some(model),
            map.map(Box::new),
            len,
        ))),
    }
}

async fn load_checkpoint(shared: &ExperienceShared) -> LoadOutcome {
    let Some(dir) = shared.state_dir.clone() else {
        return LoadOutcome::Missing;
    };
    let path = per_checkpoint_path(&dir, shared.scope);
    let backup = path.with_extension("exp.1");
    let join = tokio::task::spawn_blocking(move || -> Result<DiskLoad, ExpError> {
        match read_one_checkpoint(&path) {
            Ok(Some((meta, store, model, map, bytes))) => Ok(DiskLoad::Loaded {
                meta: Box::new(meta),
                store,
                model,
                map,
                bytes,
                recovered_corrupt: false,
            }),
            Ok(None) => match read_one_checkpoint(&backup) {
                Ok(Some((meta, store, model, map, bytes))) => Ok(DiskLoad::Loaded {
                    meta: Box::new(meta),
                    store,
                    model,
                    map,
                    bytes,
                    recovered_corrupt: false,
                }),
                Ok(None) => Ok(DiskLoad::Missing),
                Err(e) => Err(e),
            },
            Err(primary_err) => match read_one_checkpoint(&backup) {
                Ok(Some((meta, store, model, map, bytes))) => {
                    // Drop the corrupt latest file so the next save does not rotate it over
                    // the good backup generation.
                    let _ = std::fs::remove_file(&path);
                    Ok(DiskLoad::Loaded {
                        meta: Box::new(meta),
                        store,
                        model,
                        map,
                        bytes,
                        recovered_corrupt: true,
                    })
                }
                Ok(None) | Err(_) => Err(primary_err),
            },
        }
    });
    let result = tokio::time::timeout(CHECKPOINT_IO_DEADLINE, join).await;
    match result {
        Err(_) => LoadOutcome::Failed(DegradeCode::Timeout),
        Ok(Err(_)) => LoadOutcome::Failed(DegradeCode::Unavailable),
        Ok(Ok(Ok(DiskLoad::Missing))) => LoadOutcome::Missing,
        Ok(Ok(Ok(DiskLoad::Loaded {
            meta,
            store,
            model,
            map,
            bytes,
            recovered_corrupt,
        }))) => LoadOutcome::Loaded {
            meta,
            store,
            model,
            map,
            bytes,
            recovered_corrupt,
        },
        Ok(Ok(Err(ExpError::UnsupportedVersion(_)))) => {
            LoadOutcome::Failed(DegradeCode::CheckpointVersion)
        }
        Ok(Ok(Err(ExpError::TooLarge(_)))) => LoadOutcome::Failed(DegradeCode::Quota),
        Ok(Ok(Err(_))) => LoadOutcome::Failed(DegradeCode::CheckpointCorrupt),
    }
}

fn reset_outcome(report: PurgeReport) -> ResetOutcome {
    if report.complete() {
        ResetOutcome::Complete
    } else if report.removed > 0 {
        ResetOutcome::Partial
    } else {
        ResetOutcome::Failed
    }
}

fn notify_reset(shared: &ExperienceShared, all: bool, outcome: ResetOutcome) {
    let tx = shared
        .background
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(tx) = tx {
        let _ = tx.try_send(crate::reader::BackgroundMsg::ExperienceReset { all, outcome });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_layer::{
        ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, ModeCode, NodeClass, OutcomeCode,
    };
    use std::os::unix::fs::PermissionsExt as _;

    /// Shared CI runners on 4 cores can delay background training/save work far past the
    /// local tight wait. Local tests keep the strict waits; the workflow sets
    /// GORCA_CI_SKIP_SLOW=1 so functional wait deadlines are relaxed (never skipped).
    fn slow_ci() -> bool {
        matches!(std::env::var("GORCA_CI_SKIP_SLOW"), Ok(v) if !v.is_empty() && v != "0")
    }

    fn wait_ci(secs: u64) -> Duration {
        let scale = if slow_ci() { 6 } else { 1 };
        Duration::from_secs(secs.saturating_mul(scale))
    }

    fn event(scope: HashedScopeKey, day: u32, command: u16) -> ExpEvent {
        ExpEvent {
            seq: 1,
            day,
            scope,
            mode: ModeCode::Browse.code(),
            channel: ChannelCode::Key.code(),
            command,
            prev_command: None,
            node: NodeClass {
                role: 28,
                parent_role: 20,
                depth: 1,
                flags: 0,
                children: 0,
                has_text: false,
                view_mask: 1,
                status: 0,
                landmark: 0,
            },
            outcome: OutcomeCode::Advanced.code(),
            dwell: DwellBucket::Under1S.code(),
            chooser_rank: None,
            item_class: 0,
        }
    }

    fn tmpdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gorca-core-exp-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp dir");
        dir
    }

    #[tokio::test]
    async fn worker_drains_events_updates_policy_and_restarts_after_fault() {
        let dir = tmpdir("fault");
        let scope_dir = dir.join("experience");
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), [7; 32]);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        let scope = rt.scope();
        for cmd in 1..=5u16 {
            rt.note_event(event(scope, 20_000, cmd));
        }
        assert!(rt.flush(Duration::from_secs(2)).await);
        let snap = rt.policy_snapshot().expect("policy ready");
        assert_eq!(snap.total_events(), 5);
        assert_eq!(rt.counters().heuristic_updates, 5);
        // Save checkpoint through the explicit request and check 0600 mode.
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        assert!(path.exists());
        assert_eq!(rt.counters().checkpoint_saves, 1);
        // Inject a worker panic: supervisor degrades then recovers, policy survives.
        rt.inject_worker_fault(1);
        rt.note_event(event(scope, 20_001, 6));
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        let snap = rt.policy_snapshot().expect("policy after recovery");
        assert_eq!(snap.total_events(), 6);
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn corrupt_checkpoint_fails_closed_to_baseline_without_overwriting() {
        let dir = tmpdir("corrupt");
        let scope_dir = dir.join("experience");
        std::fs::create_dir_all(&scope_dir).expect("dir");
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), [8; 32]);
        let scope = rt.scope();
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        std::fs::write(&path, b"not a checkpoint").expect("seed corrupt");
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "degraded");
        assert!(rt.policy_snapshot().is_none(), "baseline fallback");
        assert_eq!(rt.counters().checkpoint_failures, 1);
        // Saving is disabled for the session: the corrupt file stays untouched.
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert_eq!(std::fs::read(&path).expect("bytes"), b"not a checkpoint");
        // Reset recovers the layer and removes the corrupt file.
        assert!(rt.reset(false));
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert!(!path.exists());
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn checkpoint_round_trips_and_reset_all_removes_scopes() {
        let dir = tmpdir("roundtrip");
        let scope_dir = dir.join("experience");
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), [9; 32]);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        let scope = rt.scope();
        for _ in 0..3 {
            rt.note_event(event(scope, 20_000, 4));
        }
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        let meta = std::fs::metadata(&path).expect("meta");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_mode = std::fs::metadata(&scope_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        // Reload in a second runtime from the same file.
        let (rt2, rx2) =
            ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), [9; 32]);
        assert_eq!(rt2.scope(), scope);
        let shared2 = rt2.shared();
        let token2 = CancellationToken::new();
        let handle2 = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared2)),
            rx2.expect("rx2"),
            token2.clone(),
        ));
        assert!(rt2.flush(Duration::from_secs(2)).await);
        let snap = rt2.policy_snapshot().expect("loaded policy");
        assert_eq!(snap.total_events(), 3);
        assert_eq!(snap.scope(), scope);
        // Write another scope file then reset all.
        let other = gorca_exp::InstallKey::from_bytes([9; 32]).scope_tag(b"other");
        let other_path = scope_dir.join(format!("{}.exp", other.file_component()));
        std::fs::write(&other_path, b"x").expect("other file");
        assert!(rt2.reset(true));
        assert!(rt2.flush(Duration::from_secs(2)).await);
        assert!(!path.exists());
        assert!(!other_path.exists());
        assert_eq!(rt2.policy_snapshot().expect("fresh").total_events(), 0);
        token.cancel();
        token2.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), handle2).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn loader_falls_back_to_previous_generation_after_crash_or_corrupt_latest() {
        // Crash window: `.exp` missing, last good generation is `.exp.1`.
        let dir = tmpdir("fallback-missing");
        let scope_key = [10u8; 32];
        let scope = gorca_exp::InstallKey::from_bytes(scope_key).scope_tag(b"global");
        let scope_dir = dir.join("experience");
        std::fs::create_dir_all(&scope_dir).expect("dir");
        let mut seed = HeuristicStore::new(scope, current_day());
        for cmd in 1..=4u16 {
            seed.apply_event(&event(scope, current_day(), cmd))
                .expect("event");
        }
        let valid = encode_exp_v1(&seed).expect("encode");
        let primary = scope_dir.join(format!("{}.exp", scope.file_component()));
        write_checkpoint_file(&scope_dir, scope, &valid).expect("seed write");
        std::fs::rename(&primary, primary.with_extension("exp.1")).expect("simulate crash");
        assert!(!primary.exists());
        let (rt, rx) =
            ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), scope_key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        assert_eq!(rt.counters().checkpoint_loads, 1);
        assert_eq!(rt.counters().checkpoint_failures, 0);
        assert_eq!(rt.policy_snapshot().expect("policy").total_events(), 4);
        // A subsequent save publishes a fresh `.exp` without discarding the backup.
        rt.note_event(event(scope, current_day(), 5));
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert!(primary.exists());
        assert!(primary.with_extension("exp.1").exists());
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);

        // Corrupt newest `.exp` with a valid `.exp.1`: load the backup and remove the corrupt
        // latest so the next save cannot rotate it over the good generation.
        let dir = tmpdir("fallback-corrupt");
        let scope_dir = dir.join("experience");
        std::fs::create_dir_all(&scope_dir).expect("dir");
        let primary = scope_dir.join(format!("{}.exp", scope.file_component()));
        write_checkpoint_file(&scope_dir, scope, &valid).expect("seed write");
        std::fs::rename(&primary, primary.with_extension("exp.1")).expect("backup");
        std::fs::write(&primary, b"corrupt newer checkpoint").expect("corrupt");
        let (rt, rx) =
            ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), scope_key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        assert_eq!(rt.policy_snapshot().expect("policy").total_events(), 4);
        assert_eq!(rt.counters().checkpoint_loads, 1);
        assert_eq!(rt.counters().checkpoint_failures, 1);
        assert!(!primary.exists(), "corrupt latest removed after fallback");
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reset_reports_confirmed_outcome_and_degrades_on_purge_failure() {
        let dir = tmpdir("reset-ack");
        let scope_dir = dir.join("experience");
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), [11; 32]);
        let (bg_tx, mut bg_rx) = mpsc::channel(8);
        rt.set_background_sender(Some(bg_tx));
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        let scope = rt.scope();
        rt.note_event(event(scope, current_day(), 2));
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        assert!(path.exists());

        assert_eq!(
            rt.request_reset(false),
            super::super::runtime::ResetDispatch::Pending
        );
        assert!(rt.flush(Duration::from_secs(2)).await);
        let msg = tokio::time::timeout(Duration::from_secs(1), bg_rx.recv())
            .await
            .expect("outcome timeout")
            .expect("outcome");
        let crate::reader::BackgroundMsg::ExperienceReset { all, outcome } = msg else {
            panic!("unexpected background message: {msg:?}");
        };
        assert!(!all);
        assert_eq!(outcome, super::super::runtime::ResetOutcome::Complete);
        assert!(!path.exists());
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");

        // Make deletion fail by replacing `.exp` with a non-empty directory.
        rt.note_event(event(scope, current_day(), 3));
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        std::fs::remove_file(&path).expect("rm");
        std::fs::create_dir_all(path.join("blocker")).expect("blocker");
        assert_eq!(
            rt.request_reset(false),
            super::super::runtime::ResetDispatch::Pending
        );
        assert!(rt.flush(Duration::from_secs(2)).await);
        let msg = tokio::time::timeout(Duration::from_secs(1), bg_rx.recv())
            .await
            .expect("outcome timeout")
            .expect("outcome");
        let crate::reader::BackgroundMsg::ExperienceReset { all, outcome } = msg else {
            panic!("unexpected background message: {msg:?}");
        };
        assert!(!all);
        assert_eq!(outcome, super::super::runtime::ResetOutcome::Failed);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "degraded");
        assert!(rt.counters().checkpoint_failures >= 1);
        assert!(path.is_dir(), "unremovable checkpoint left in place");
        // Saving stays disabled after a failed purge.
        rt.note_event(event(scope, current_day(), 4));
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(2)).await);
        assert!(path.is_dir());

        // Retry after fixing the filesystem: reset recovers and confirms success.
        std::fs::remove_dir_all(&path).expect("rm blocker");
        assert_eq!(
            rt.request_reset(false),
            super::super::runtime::ResetDispatch::Pending
        );
        assert!(rt.flush(Duration::from_secs(2)).await);
        let msg = tokio::time::timeout(Duration::from_secs(1), bg_rx.recv())
            .await
            .expect("outcome timeout")
            .expect("outcome");
        let crate::reader::BackgroundMsg::ExperienceReset { outcome, .. } = msg else {
            panic!("unexpected background message: {msg:?}");
        };
        assert_eq!(outcome, super::super::runtime::ResetOutcome::Complete);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        assert!(!path.exists());
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reset_all_continues_past_a_blocked_scope_and_reports_partial_failure() {
        let dir = tmpdir("reset-all");
        let scope_dir = dir.join("experience");
        std::fs::create_dir_all(&scope_dir).expect("dir");
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), [12; 32]);
        let (bg_tx, mut bg_rx) = mpsc::channel(8);
        rt.set_background_sender(Some(bg_tx));
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        let other = scope_dir.join(format!(
            "{}.exp",
            gorca_exp::InstallKey::from_bytes([12; 32])
                .scope_tag(b"other")
                .file_component()
        ));
        std::fs::write(&other, b"other").expect("other");
        let blocked = scope_dir.join("blocked.exp");
        std::fs::create_dir_all(blocked.join("blocker")).expect("blocked");
        assert_eq!(
            rt.request_reset(true),
            super::super::runtime::ResetDispatch::Pending
        );
        assert!(rt.flush(Duration::from_secs(2)).await);
        let msg = tokio::time::timeout(Duration::from_secs(1), bg_rx.recv())
            .await
            .expect("outcome timeout")
            .expect("outcome");
        let crate::reader::BackgroundMsg::ExperienceReset { all, outcome } = msg else {
            panic!("unexpected background message: {msg:?}");
        };
        assert!(all);
        assert_eq!(outcome, super::super::runtime::ResetOutcome::Partial);
        assert!(
            !other.exists(),
            "regular scope file removed despite blocked file"
        );
        assert!(blocked.is_dir());
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "degraded");
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bounded_ring_drops_oldest_and_counts_drops() {
        let scope = HashedScopeKey::from_hmac_tag(1);
        let (rt, _rx) = ExperienceRuntime::enabled_with_key(true, None, [1; 32]);
        let capacity = super::super::runtime::EVENT_RING_CAPACITY;
        for i in 0..(capacity + 5) {
            rt.note_event(event(scope, 1, u16::try_from(i).unwrap_or(1)));
        }
        assert_eq!(rt.pending_events(), capacity);
        assert_eq!(rt.counters().events, (capacity + 5) as u64);
        assert_eq!(rt.counters().events_dropped, 5);
        assert_eq!(rt.counters().checkpoint_saves, 0);
        // Off runtime is inert.
        let off = ExperienceRuntime::off();
        off.note_event(event(scope, 1, 1));
        assert_eq!(off.pending_events(), 0);
        assert_eq!(off.counters().events, 0);
        assert!(off.policy_snapshot().is_none());
        assert!(!off.reset(true));
        let extra = off.counters_extra();
        assert!(extra.contains("exp_events = 0"));
        assert!(extra.contains("exp_layer_experience_heuristics = "));
    }

    fn model_event(
        scope: HashedScopeKey,
        day: u32,
        command: crate::commands::CoreCmd,
        prev: Option<crate::commands::CoreCmd>,
    ) -> ExpEvent {
        ExpEvent {
            seq: 1,
            day,
            scope,
            mode: ModeCode::Focus.code(),
            channel: ChannelCode::Key.code(),
            command: command as u16,
            prev_command: prev.map(|c| c as u16),
            node: NodeClass {
                role: 28,
                parent_role: 20,
                depth: 2,
                flags: 0,
                children: 0,
                has_text: false,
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

    fn feed_model_events(rt: &ExperienceRuntime, scope: HashedScopeKey, day: u32, count: usize) {
        use crate::commands::CoreCmd;
        for i in 0..count {
            let cmd = if i % 3 == 0 {
                CoreCmd::ObjectPrev
            } else {
                CoreCmd::ObjectNext
            };
            let prev = if i % 2 == 0 {
                Some(CoreCmd::ObjectNext)
            } else {
                Some(CoreCmd::ObjectPrev)
            };
            rt.note_event(model_event(scope, day, cmd, prev));
        }
    }

    fn map_event(
        scope: HashedScopeKey,
        day: u32,
        command: crate::commands::CoreCmd,
        prev: Option<crate::commands::CoreCmd>,
        i: usize,
    ) -> ExpEvent {
        let mut e = model_event(scope, day, command, prev);
        e.mode = u8::try_from(i % 6).unwrap_or(0);
        e.node.role = u16::try_from(20 + (i % 5) * 8).unwrap_or(0);
        e.node.depth = u8::try_from(i % 16).unwrap_or(0);
        e.prev_command = prev.map(|c| c as u16);
        e.outcome = if i.is_multiple_of(4) { 4 } else { 1 };
        e
    }

    fn feed_map_events(rt: &ExperienceRuntime, scope: HashedScopeKey, day: u32, count: usize) {
        use crate::commands::CoreCmd;
        for i in 0..count {
            let cmd = if i % 3 == 0 {
                CoreCmd::ObjectPrev
            } else {
                CoreCmd::ObjectNext
            };
            let prev = if i % 2 == 0 {
                CoreCmd::ObjectNext
            } else {
                CoreCmd::ObjectPrev
            };
            rt.note_event(map_event(scope, day, cmd, Some(prev), i));
        }
    }

    #[tokio::test]
    async fn map_worker_builds_persists_reloads_and_resets_map_section() {
        let dir = tmpdir("map-roundtrip");
        let scope_dir = dir.join("experience");
        let key = [26u8; 32];
        let (rt, rx) =
            ExperienceRuntime::enabled_with_map(false, false, true, Some(scope_dir.clone()), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(wait_ci(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_MAP_EXPERIENCE), "starting");
        assert!(rt.map_snapshot().is_none());
        let scope = rt.scope();
        let day = current_day();
        feed_map_events(&rt, scope, day, 256);
        rt.request_train();
        assert!(rt.flush(wait_ci(5)).await);
        let snap = rt.map_snapshot().expect("map built and published");
        assert!(snap.state.total_items() >= 12);
        assert_eq!(rt.layer_state_name(LAYER_MAP_EXPERIENCE), "ready");
        assert!(rt.counters().map_builds >= 1);
        assert!(rt.counters().map_bytes > 0);
        rt.request_save();
        assert!(rt.flush(wait_ci(5)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        let bytes = std::fs::read(&path).expect("map checkpoint");
        let (meta, _, _, map) =
            gorca_exp::decode_exp_v2_with_map(&bytes).expect("decode map checkpoint");
        assert!(
            meta.table_versions
                .contains(&gorca_layer::CheckpointTable::ExpMapV1)
        );
        assert_eq!(map.as_ref(), Some(snap.state.as_ref()));
        assert_eq!(rt.counters().checkpoint_saves, 1);
        token.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle).await;

        // A fresh runtime reloads the persisted map before any new event.
        let (rt2, rx2) =
            ExperienceRuntime::enabled_with_map(false, false, true, Some(scope_dir.clone()), key);
        let shared2 = rt2.shared();
        let token2 = CancellationToken::new();
        let handle2 = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared2)),
            rx2.expect("rx2"),
            token2.clone(),
        ));
        assert!(rt2.flush(wait_ci(2)).await);
        let loaded = rt2.map_snapshot().expect("reloaded map snapshot");
        assert_eq!(loaded.state.as_ref(), snap.state.as_ref());
        assert_eq!(rt2.layer_state_name(LAYER_MAP_EXPERIENCE), "ready");
        assert!(rt2.counters().checkpoint_loads >= 1);
        // Reset deletes the map section and clears the published snapshot.
        assert!(rt2.reset(false));
        assert!(rt2.flush(wait_ci(5)).await);
        assert!(rt2.map_snapshot().is_none());
        assert!(!path.exists());
        assert_eq!(rt2.layer_state_name(LAYER_MAP_EXPERIENCE), "ready");
        token2.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle2).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn model_worker_trains_saves_v2_reloads_and_resets() {
        use crate::commands::CoreCmd;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tmpdir("model-roundtrip");
        let scope_dir = dir.join("experience");
        let key = [21u8; 32];
        let (rt, rx) =
            ExperienceRuntime::enabled_with_model(false, true, Some(scope_dir.clone()), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(wait_ci(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_MODEL), "ready");
        let cold = rt.model_snapshot().expect("cold model published");
        assert_eq!(cold.observations(), 0);
        assert!(!cold.is_warm());
        let scope = rt.scope();
        let day = current_day();
        let _ = CoreCmd::ObjectNext;
        feed_model_events(&rt, scope, day, 300);
        assert!(rt.flush(wait_ci(2)).await);
        rt.request_train();
        assert!(rt.flush(wait_ci(5)).await);
        assert!(rt.counters().model_steps >= 1, "training ran");
        let snap = rt.model_snapshot().expect("warm model");
        assert!(snap.observations() > 0);
        assert!(snap.is_warm());
        assert_eq!(snap.model().config().hidden(), 32);
        rt.request_save();
        assert!(rt.flush(wait_ci(5)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        assert!(path.exists());
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&scope_dir)
                .expect("dir")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let bytes = std::fs::read(&path).expect("bytes");
        assert_eq!(&bytes[..4], b"GEXP");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2);
        let (meta, _, state) = gorca_exp::decode_exp_v2(&bytes).expect("decode v2");
        assert_eq!(meta.scope, scope);
        assert!(state.adam_step > 0);
        assert_eq!(
            state.observations, 0,
            "observations are session state (SPEC.md section 9), never persisted"
        );
        let text = String::from_utf8_lossy(&bytes);
        for canary in ["secret", "Password", "https://", "Alice"] {
            assert!(!text.contains(canary), "checkpoint leaked {canary}");
        }
        let saved_obs = 0;

        // Reload from the v2 checkpoint in a second runtime.
        let (rt2, rx2) =
            ExperienceRuntime::enabled_with_model(false, true, Some(scope_dir.clone()), key);
        let shared2 = rt2.shared();
        let token2 = CancellationToken::new();
        let handle2 = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared2)),
            rx2.expect("rx2"),
            token2.clone(),
        ));
        assert!(rt2.flush(wait_ci(2)).await);
        assert_eq!(rt2.layer_state_name(LAYER_EXPERIENCE_MODEL), "ready");
        let loaded = rt2.model_snapshot().expect("loaded model");
        assert_eq!(loaded.observations(), saved_obs);
        assert!(
            !loaded.is_warm(),
            "cold-start shrinkage counts the running session only (SPEC.md section 7)"
        );
        assert!(rt2.counters().checkpoint_loads >= 1);
        assert!(rt2.counters().checkpoint_bytes >= bytes.len() as u64);

        // Reset removes both generations and publishes a cold model again.
        assert!(rt2.reset(false));
        assert!(rt2.flush(wait_ci(5)).await);
        assert!(!path.exists());
        assert!(!path.with_extension("exp.1").exists());
        assert_eq!(rt2.layer_state_name(LAYER_EXPERIENCE_MODEL), "ready");
        let fresh = rt2.model_snapshot().expect("fresh model");
        assert_eq!(fresh.observations(), 0);
        token.cancel();
        token2.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle).await;
        let _ = tokio::time::timeout(wait_ci(2), handle2).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn model_fault_rolls_back_disables_and_never_serves_poisoned_weights() {
        let dir = tmpdir("model-fault");
        let scope_dir = dir.join("experience");
        let (rt, rx) =
            ExperienceRuntime::enabled_with_model(false, true, Some(scope_dir), [22u8; 32]);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(wait_ci(2)).await);
        let scope = rt.scope();
        let day = current_day();
        feed_model_events(&rt, scope, day, 40);
        assert!(rt.flush(wait_ci(2)).await);
        rt.inject_model_fault(1);
        rt.request_train();
        assert!(rt.flush(wait_ci(5)).await);
        assert_eq!(rt.counters().model_rollbacks, 1);
        assert!(
            rt.model_snapshot().is_none(),
            "model disabled after divergence"
        );
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_MODEL), "degraded");
        let steps = rt.counters().model_steps;
        // Further events and train requests do not train a disabled model.
        feed_model_events(&rt, scope, day, 40);
        rt.request_train();
        assert!(rt.flush(wait_ci(2)).await);
        assert_eq!(rt.counters().model_steps, steps);
        assert_eq!(rt.counters().model_rollbacks, 1);
        // Reset recovers the model layer cold.
        assert!(rt.reset(false));
        assert!(rt.flush(wait_ci(5)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_MODEL), "ready");
        let fresh = rt.model_snapshot().expect("recovered model");
        assert_eq!(fresh.observations(), 0);
        token.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn corrupt_v2_checkpoint_fails_closed_untouched_and_reset_recovers() {
        let dir = tmpdir("model-corrupt");
        let scope_dir = dir.join("experience");
        std::fs::create_dir_all(&scope_dir).expect("dir");
        let key = [23u8; 32];
        let (probe, _) = ExperienceRuntime::enabled_with_model(false, true, None, key);
        let scope = probe.scope();
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        std::fs::write(&path, b"not a v2 checkpoint").expect("seed corrupt");
        let (rt, rx) =
            ExperienceRuntime::enabled_with_model(false, true, Some(scope_dir.clone()), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(wait_ci(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_MODEL), "degraded");
        assert!(
            rt.model_snapshot().is_none(),
            "baseline fallback on corrupt v2"
        );
        assert_eq!(rt.counters().checkpoint_failures, 1);
        rt.request_save();
        assert!(rt.flush(wait_ci(2)).await);
        assert_eq!(std::fs::read(&path).expect("bytes"), b"not a v2 checkpoint");
        assert!(rt.reset(false));
        assert!(rt.flush(wait_ci(5)).await);
        assert!(!path.exists());
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_MODEL), "ready");
        assert!(rt.model_snapshot().is_some());
        token.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn worker_loads_v1_and_migrates_to_v2_preserving_heuristic_aggregates() {
        let dir = tmpdir("model-v1-migrate");
        let scope_dir = dir.join("experience");
        std::fs::create_dir_all(&scope_dir).expect("dir");
        let key = [24u8; 32];
        let (probe, _) = ExperienceRuntime::enabled_with_key(true, None, key);
        let scope = probe.scope();
        let day = current_day();
        let mut seed = HeuristicStore::new(scope, day);
        for i in 0..8u16 {
            seed.apply_event(&model_event(
                scope,
                day,
                if i % 2 == 0 {
                    crate::commands::CoreCmd::ObjectNext
                } else {
                    crate::commands::CoreCmd::ObjectPrev
                },
                Some(crate::commands::CoreCmd::ObjectNext),
            ))
            .expect("seed event");
        }
        let v1 = encode_exp_v1(&seed).expect("v1");
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        std::fs::write(&path, &v1).expect("write v1");
        let (rt, rx) =
            ExperienceRuntime::enabled_with_model(true, true, Some(scope_dir.clone()), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(wait_ci(2)).await);
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_HEURISTICS), "ready");
        assert_eq!(rt.layer_state_name(LAYER_EXPERIENCE_MODEL), "ready");
        assert_eq!(
            rt.policy_snapshot()
                .expect("heuristic loaded")
                .total_events(),
            8
        );
        let model = rt.model_snapshot().expect("migrated model");
        assert_eq!(model.observations(), 0, "migrated model is cold");
        rt.request_save();
        assert!(rt.flush(wait_ci(5)).await);
        let bytes = std::fs::read(&path).expect("v2 bytes");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 2);
        let (_, store, state) = gorca_exp::decode_exp_v2(&bytes).expect("decode migrated");
        assert_eq!(store.total_events(), 8);
        assert_eq!(state.observations, 0);
        token.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn model_worker_cancels_during_training_without_leaving_temp_files() {
        let dir = tmpdir("model-cancel");
        let scope_dir = dir.join("experience");
        let (rt, rx) =
            ExperienceRuntime::enabled_with_model(false, true, Some(scope_dir.clone()), [25u8; 32]);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        let scope = rt.scope();
        feed_model_events(&rt, scope, current_day(), 300);
        rt.request_train();
        tokio::time::sleep(Duration::from_millis(2)).await;
        token.cancel();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), handle)
                .await
                .is_ok(),
            "worker exits promptly on cancellation"
        );
        if scope_dir.exists() {
            assert!(
                !std::fs::read_dir(&scope_dir).expect("rd").any(|e| e
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp-")),
                "no partial temp checkpoint after cancellation"
            );
            let path = scope_dir.join(format!("{}.exp", scope.file_component()));
            if path.exists() {
                let bytes = std::fs::read(&path).expect("ckpt");
                assert!(gorca_exp::decode_exp_v2(&bytes).is_ok());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mixed_browse_events_do_not_disable_model_with_false_validation_divergence() {
        use crate::commands::CoreCmd;
        let dir = tmpdir("browse-validation");
        let scope_dir = dir.join("experience");
        let key = [28u8; 32];
        let (rt, rx) = ExperienceRuntime::enabled_with_model(false, true, Some(scope_dir), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(wait_ci(2)).await);
        let scope = rt.scope();
        let day = current_day();
        // 18 valid Focus/General training entries.
        for i in 0..18 {
            rt.note_event(model_event(
                scope,
                day,
                if i % 2 == 0 {
                    CoreCmd::ObjectNext
                } else {
                    CoreCmd::ObjectPrev
                },
                Some(CoreCmd::ObjectPrev),
            ));
        }
        // One valid Browse validation entry.
        let mut valid_browse = model_event(scope, day, CoreCmd::BrowseCursorNextLine, None);
        valid_browse.mode = ModeCode::Browse.code();
        rt.note_event(valid_browse);
        // One object.next recorded in Browse: outside the Browse candidate mask and dropped.
        let mut invalid_browse = model_event(scope, day, CoreCmd::ObjectNext, None);
        invalid_browse.mode = ModeCode::Browse.code();
        rt.note_event(invalid_browse);
        assert!(rt.flush(wait_ci(2)).await);
        rt.request_train();
        assert!(rt.flush(wait_ci(3)).await);
        assert!(
            rt.model_snapshot().is_some(),
            "model stays enabled after invalid Browse entry"
        );
        assert_eq!(rt.counters().model_rollbacks, 0);
        assert!(rt.counters().events_dropped >= 1);
        token.cancel();
        let _ = tokio::time::timeout(wait_ci(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timed_out_checkpoint_save_after_reset_cannot_resurrect_files() {
        let dir = tmpdir("slow-save-reset");
        let scope_dir = dir.join("experience");
        let key = [29u8; 32];
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        let scope = rt.scope();
        rt.note_event(event(scope, current_day(), 4));
        rt.inject_checkpoint_delay_ms(1200);
        rt.request_save();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(rt.reset(false));
        assert!(rt.flush(Duration::from_secs(3)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        assert!(!path.exists(), "reset purged before the late writer woke");
        // Wait past the injected slow write; the stale token must not publish or leave temp files.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            !path.exists(),
            "timed-out pre-reset save must not resurrect .exp"
        );
        assert!(!path.with_extension("exp.1").exists());
        assert!(
            !std::fs::read_dir(&scope_dir).expect("rd").any(|e| e
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "cancelled writer removes its staged temp file"
        );
        assert_eq!(rt.counters().checkpoint_saves, 0);
        assert!(rt.counters().checkpoint_failures >= 1);
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timed_out_checkpoint_save_cannot_overwrite_a_later_save() {
        let dir = tmpdir("slow-save-order");
        let scope_dir = dir.join("experience");
        let key = [30u8; 32];
        let (rt, rx) = ExperienceRuntime::enabled_with_key(true, Some(scope_dir.clone()), key);
        let shared = rt.shared();
        let token = CancellationToken::new();
        let handle = tokio::spawn(run_worker_supervised(
            ExperienceRuntime::from_shared(Arc::clone(&shared)),
            rx.expect("rx"),
            token.clone(),
        ));
        assert!(rt.flush(Duration::from_secs(2)).await);
        let scope = rt.scope();
        rt.note_event(event(scope, current_day(), 4));
        rt.inject_checkpoint_delay_ms(1500);
        rt.request_save();
        tokio::time::sleep(Duration::from_millis(100)).await;
        rt.note_event(event(scope, current_day(), 5));
        tokio::time::sleep(Duration::from_millis(700)).await;
        rt.inject_checkpoint_delay_ms(0);
        rt.request_save();
        assert!(rt.flush(Duration::from_secs(3)).await);
        let path = scope_dir.join(format!("{}.exp", scope.file_component()));
        let published = std::fs::read(&path).expect("second save published");
        assert!(gorca_exp::decode_exp_v1(&published).is_ok());
        // Wait until the first slow writer would have woken, then verify it did not overwrite.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let after = std::fs::read(&path).expect("checkpoint still there");
        assert_eq!(
            published, after,
            "superseded slow save must not replace the newer checkpoint"
        );
        assert!(
            !std::fs::read_dir(&scope_dir).expect("rd").any(|e| e
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")),
            "no temp files left"
        );
        token.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
