// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared state, policy snapshots, bounded event ring, counters and layer registry of the local
//! experience layer (ADR-0039 §4, §7).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gorca_config::ExperimentalSettings;
use gorca_exp::{
    CheckpointGate, ExpError, ExperienceMapState, HeuristicStore, InstallKey, ModelPolicy,
};
use gorca_layer::{
    Capabilities, DegradeCode, EXP_V1, EXP_V2, LayerBudgets, LayerDescriptor, LayerEvent,
    LayerHealth, LayerId, LayerKind, LayerRegistry, LayerState, MAP_V1, PrivacyClass, capability,
};
use gorca_rt::mpsc;

/// Bounded worker command queue depth.
pub const EXPERIENCE_QUEUE: usize = 16;
/// Bounded event ring capacity (fixed-size POD events; never an event trace on disk).
pub const EVENT_RING_CAPACITY: usize = 256;
/// Interactive deadline of a suggestion query (ADR-0039 §4.2).
pub const EXP_QUERY_DEADLINE: Duration = Duration::from_millis(50);
/// Idle/activity interval between checkpoint saves (at most every 5 minutes).
pub const CHECKPOINT_SAVE_INTERVAL: Duration = Duration::from_secs(300);
/// Deadline of one checkpoint load or save on the blocking thread.
pub const CHECKPOINT_IO_DEADLINE: Duration = Duration::from_millis(750);
/// Recurrent-model training trigger: events since the last batch.
pub const MODEL_TRAIN_EVENTS: u64 = gorca_exp::TRAIN_EVENT_TRIGGER;
/// Recurrent-model training trigger: idle window with pending events.
pub const MODEL_TRAIN_IDLE: Duration = gorca_exp::TRAIN_IDLE;
/// Recurrent-model training slice budget (chunking/preemption unit).
pub const MODEL_TRAIN_SLICE: Duration = gorca_exp::TRAIN_SLICE_BUDGET;
/// Recurrent-model RAM-only replay cap (never persisted).
pub const MODEL_REPLAY_MAX_BYTES: usize = gorca_exp::REPLAY_MAX_BYTES;

/// Stable layer id of the deterministic heuristic policy.
pub const LAYER_EXPERIENCE_HEURISTICS: &str = "experience.heuristics";
/// Stable layer id of the reserved recurrent model.
pub const LAYER_EXPERIENCE_MODEL: &str = "experience.model";
/// Stable layer id of the reserved content map.
pub const LAYER_MAP_CONTENT: &str = "map.content";
/// Stable layer id of the experience map.
pub const LAYER_MAP_EXPERIENCE: &str = "map.experience";

/// Published immutable experience-map generation (codebook + counts only).
#[derive(Clone, Debug)]
pub struct ExperienceMapSnapshot {
    /// Monotonic generation counter inside this process.
    pub generation: u64,
    /// Persisted-style codebook and counts (no text, raw events or vectors).
    pub state: std::sync::Arc<ExperienceMapState>,
}

/// Coarse day bucket from the wall clock (`UNIX_EPOCH` / 86400); raw timestamps are never
/// stored in events or checkpoints.
#[must_use]
pub fn current_day() -> u32 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    u32::try_from(secs / 86_400).unwrap_or(u32::MAX)
}

/// One worker command (bounded queue; never on the Reader key path).
#[derive(Debug)]
pub enum ExperienceRequest {
    /// Cancel work, clear aggregates and delete checkpoint(s).
    Reset { all: bool },
    /// Persist the current aggregate checkpoint.
    Save,
    /// Internal/test seam: schedule a recurrent-model training batch now.
    Train,
    /// Test/control barrier: ack once all earlier requests were processed.
    Barrier(tokio::sync::oneshot::Sender<()>),
}

/// Confirmed outcome of a checkpoint purge requested by `experience.reset`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResetOutcome {
    /// Every targeted checkpoint file was deleted (or was already absent).
    Complete,
    /// Some checkpoint files were deleted and at least one deletion failed.
    Partial,
    /// No checkpoint file could be deleted or the purge could not run.
    Failed,
}

/// Immediate disposition of a reset request on the Reader path.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResetDispatch {
    /// The experience layer is off.
    Unavailable,
    /// The worker accepted the reset and will report `ResetOutcome` asynchronously.
    Pending,
    /// The reset completed synchronously (in-memory only, no checkpoint to delete).
    Complete,
    /// The reset could not be dispatched to a worker.
    Failed,
}

/// Fixed-capacity drop-oldest event ring. The events are POD integer codes only.
pub(crate) struct EventRing {
    slots: Box<[Option<gorca_layer::ExpEvent>]>,
    head: usize,
    len: usize,
    dropped_total: u64,
}

impl EventRing {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(EVENT_RING_CAPACITY);
        for _ in 0..EVENT_RING_CAPACITY {
            slots.push(None);
        }
        Self {
            slots: slots.into_boxed_slice(),
            head: 0,
            len: 0,
            dropped_total: 0,
        }
    }

    /// Push one event, dropping the oldest when full; returns true when an event was dropped.
    pub(crate) fn push(&mut self, event: gorca_layer::ExpEvent) -> bool {
        if self.len == EVENT_RING_CAPACITY {
            self.slots[self.head] = Some(event);
            self.head = (self.head + 1) % EVENT_RING_CAPACITY;
            self.dropped_total = self.dropped_total.saturating_add(1);
            true
        } else {
            let at = (self.head + self.len) % EVENT_RING_CAPACITY;
            self.slots[at] = Some(event);
            self.len += 1;
            false
        }
    }

    pub(crate) fn take_all(&mut self) -> Vec<gorca_layer::ExpEvent> {
        let mut out = Vec::with_capacity(self.len);
        for _ in 0..self.len {
            let at = self.head;
            if let Some(event) = self.slots[at].take() {
                out.push(event);
            }
            self.head = (self.head + 1) % EVENT_RING_CAPACITY;
        }
        self.len = 0;
        self.head = 0;
        out
    }

    pub(crate) fn clear(&mut self) -> u64 {
        for slot in &mut self.slots {
            *slot = None;
        }
        self.head = 0;
        self.len = 0;
        self.dropped_total
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn dropped_total(&self) -> u64 {
        self.dropped_total
    }
}

/// Counters exposed through `gorca ctl status` / `counters.toml [extra]`: counts, bytes and
/// versions only (no text, keys or event bodies).
#[derive(Debug, Default)]
pub struct ExperienceCounters {
    pub events: AtomicU64,
    pub events_dropped: AtomicU64,
    pub heuristic_updates: AtomicU64,
    pub model_steps: AtomicU64,
    pub model_rollbacks: AtomicU64,
    pub checkpoint_saves: AtomicU64,
    pub checkpoint_loads: AtomicU64,
    pub checkpoint_failures: AtomicU64,
    pub checkpoint_bytes: AtomicU64,
    pub predict_queries: AtomicU64,
    pub map_builds: AtomicU64,
    pub map_updates: AtomicU64,
    pub map_failures: AtomicU64,
    pub map_bytes: AtomicU64,
}

/// Snapshot of [`ExperienceCounters`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ExperienceCountersSnapshot {
    pub events: u64,
    pub events_dropped: u64,
    pub heuristic_updates: u64,
    pub model_steps: u64,
    pub model_rollbacks: u64,
    pub checkpoint_saves: u64,
    pub checkpoint_loads: u64,
    pub checkpoint_failures: u64,
    pub checkpoint_bytes: u64,
    pub predict_queries: u64,
    pub map_builds: u64,
    pub map_updates: u64,
    pub map_failures: u64,
    pub map_bytes: u64,
}

impl ExperienceCounters {
    #[must_use]
    pub fn snapshot(&self) -> ExperienceCountersSnapshot {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        ExperienceCountersSnapshot {
            events: g(&self.events),
            events_dropped: g(&self.events_dropped),
            heuristic_updates: g(&self.heuristic_updates),
            model_steps: g(&self.model_steps),
            model_rollbacks: g(&self.model_rollbacks),
            checkpoint_saves: g(&self.checkpoint_saves),
            checkpoint_loads: g(&self.checkpoint_loads),
            checkpoint_failures: g(&self.checkpoint_failures),
            checkpoint_bytes: g(&self.checkpoint_bytes),
            predict_queries: g(&self.predict_queries),
            map_builds: g(&self.map_builds),
            map_updates: g(&self.map_updates),
            map_failures: g(&self.map_failures),
            map_bytes: g(&self.map_bytes),
        }
    }
}

/// Shared, cloneable state of one experience runtime.
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct ExperienceShared {
    pub(crate) enabled: bool,
    pub(crate) heuristics: bool,
    pub(crate) model: bool,
    pub(crate) map: bool,
    pub(crate) map_surface: bool,
    pub(crate) scope: gorca_layer::HashedScopeKey,
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) ring: Option<Mutex<EventRing>>,
    pub(crate) notify: tokio::sync::Notify,
    pub(crate) policy: Mutex<Option<Arc<HeuristicStore>>>,
    /// Published immutable recurrent-model snapshot (weights only; moments stay on the worker).
    pub(crate) model_policy: Mutex<Option<Arc<ModelPolicy>>>,
    /// Published immutable experience-map snapshot (codebook + counts only).
    pub(crate) map_policy: Mutex<Option<Arc<ExperienceMapSnapshot>>>,
    pub(crate) counters: ExperienceCounters,
    pub(crate) layers: Mutex<LayerRegistry>,
    pub(crate) tx: Mutex<Option<mpsc::Sender<ExperienceRequest>>>,
    /// Set when a checkpoint failed to load: never overwrite the untouched file this session.
    pub(crate) persist_ok: Mutex<bool>,
    /// Pending reset request (`Some(all)`); survives a full command queue and restarts.
    pub(crate) pending_reset: Mutex<Option<bool>>,
    /// Publication gate shared with blocking checkpoint writers (reset epoch/save sequence).
    pub(crate) checkpoint_gate: Arc<CheckpointGate>,
    /// Delivery sink for asynchronous worker outcomes (reset confirmation).
    pub(crate) background: Mutex<Option<mpsc::Sender<crate::reader::BackgroundMsg>>>,
    /// Test-only fault injection for the supervised worker (0 none, 1 panic next drain).
    #[cfg(test)]
    pub(crate) worker_fault: std::sync::atomic::AtomicU8,
    /// Test-only fault injection for the model trainer (0 none, 1 poison weights next batch).
    #[cfg(test)]
    pub(crate) model_fault: std::sync::atomic::AtomicU8,
    /// Test-only slow-checkpoint-write delay in milliseconds (before the blocking write).
    #[cfg(test)]
    pub(crate) checkpoint_delay_ms: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for ExperienceShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExperienceShared")
            .field("enabled", &self.enabled)
            .field("heuristics", &self.heuristics)
            .finish_non_exhaustive()
    }
}

/// Cloneable handle shared by the Reader, the worker and the daemon counters.
#[derive(Clone)]
pub struct ExperienceRuntime {
    shared: Arc<ExperienceShared>,
}

impl std::fmt::Debug for ExperienceRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExperienceRuntime")
            .field("enabled", &self.shared.enabled)
            .field("heuristics", &self.shared.heuristics)
            .field("model", &self.shared.model)
            .field("map", &self.shared.map)
            .finish_non_exhaustive()
    }
}

impl Default for ExperienceRuntime {
    fn default() -> Self {
        Self::off()
    }
}

impl ExperienceRuntime {
    /// Master flag off (or no active child): no ring, channel, worker, key derivation, file or
    /// cache allocation.
    #[must_use]
    pub fn off() -> Self {
        Self {
            shared: Arc::new(ExperienceShared {
                enabled: false,
                heuristics: false,
                model: false,
                map: false,
                map_surface: false,
                scope: gorca_layer::HashedScopeKey(0),
                state_dir: None,
                ring: None,
                notify: tokio::sync::Notify::new(),
                policy: Mutex::new(None),
                model_policy: Mutex::new(None),
                map_policy: Mutex::new(None),
                counters: ExperienceCounters::default(),
                layers: Mutex::new(LayerRegistry::new()),
                tx: Mutex::new(None),
                persist_ok: Mutex::new(true),
                pending_reset: Mutex::new(None),
                checkpoint_gate: Arc::new(CheckpointGate::new()),
                background: Mutex::new(None),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                model_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                checkpoint_delay_ms: std::sync::atomic::AtomicU64::new(0),
            }),
        }
    }

    /// Build the runtime from effective startup settings. Only `experience` with an active child
    /// produces a worker channel; off/safe mode returns [`Self::off`] and `None`.
    #[must_use]
    pub fn from_experimental(
        settings: &ExperimentalSettings,
        state_dir: Option<PathBuf>,
    ) -> (Self, Option<mpsc::Receiver<ExperienceRequest>>) {
        let heuristics = settings.experience_heuristics_effective();
        let model = settings.experience_model_effective();
        let map = settings.experience_map_effective();
        let map_surface = settings.map_surface_effective();
        if !settings.experience_effective() || !(heuristics || model || map) {
            if map_surface {
                return (Self::map_surface_only(), None);
            }
            return (Self::off(), None);
        }
        let (key, dir) = match state_dir {
            Some(dir) => match prepare_state_dir(&dir) {
                Ok((key, dir)) => (key, Some(dir)),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "experience checkpoint key unavailable; running in-memory only"
                    );
                    (InstallKey::generate(), None)
                }
            },
            None => (InstallKey::generate(), None),
        };
        let scope = key.scope_tag(b"global");
        Self::enabled_inner(
            heuristics,
            model,
            map,
            map_surface,
            scope,
            dir,
            #[cfg(test)]
            None,
        )
    }

    /// Deterministic test/daemon constructor with an explicit install key and scope dir.
    #[doc(hidden)]
    #[must_use]
    pub fn enabled_with_key(
        heuristics: bool,
        state_dir: Option<PathBuf>,
        key: [u8; 32],
    ) -> (Self, Option<mpsc::Receiver<ExperienceRequest>>) {
        let key = InstallKey::from_bytes(key);
        let scope = key.scope_tag(b"global");
        Self::enabled_inner(
            heuristics,
            false,
            false,
            false,
            scope,
            state_dir,
            #[cfg(test)]
            None,
        )
    }

    /// Deterministic test constructor with explicit heuristics/model flags, install key and
    /// scope directory.
    #[doc(hidden)]
    #[must_use]
    pub fn enabled_with_model(
        heuristics: bool,
        model: bool,
        state_dir: Option<PathBuf>,
        key: [u8; 32],
    ) -> (Self, Option<mpsc::Receiver<ExperienceRequest>>) {
        let key = InstallKey::from_bytes(key);
        let scope = key.scope_tag(b"global");
        Self::enabled_inner(
            heuristics,
            model,
            false,
            false,
            scope,
            state_dir,
            #[cfg(test)]
            None,
        )
    }

    /// Deterministic test constructor with explicit heuristics/model/map flags, install key and
    /// scope directory.
    #[doc(hidden)]
    #[must_use]
    pub fn enabled_with_map(
        heuristics: bool,
        model: bool,
        map: bool,
        state_dir: Option<PathBuf>,
        key: [u8; 32],
    ) -> (Self, Option<mpsc::Receiver<ExperienceRequest>>) {
        let key = InstallKey::from_bytes(key);
        let scope = key.scope_tag(b"global");
        Self::enabled_inner(
            heuristics,
            model,
            map,
            false,
            scope,
            state_dir,
            #[cfg(test)]
            None,
        )
    }

    #[allow(clippy::fn_params_excessive_bools)]
    fn enabled_inner(
        heuristics: bool,
        model: bool,
        map: bool,
        map_surface: bool,
        scope: gorca_layer::HashedScopeKey,
        state_dir: Option<PathBuf>,
        #[cfg(test)] _unused: Option<()>,
    ) -> (Self, Option<mpsc::Receiver<ExperienceRequest>>) {
        let (tx, rx) = mpsc::channel(EXPERIENCE_QUEUE);
        let mut registry = LayerRegistry::new();
        insert_descriptors(&mut registry, heuristics, model, map, map_surface);
        let policy = if heuristics {
            Some(Arc::new(HeuristicStore::new(scope, current_day())))
        } else {
            None
        };
        let rt = Self {
            shared: Arc::new(ExperienceShared {
                enabled: true,
                heuristics,
                model,
                map,
                map_surface,
                scope,
                state_dir,
                ring: Some(Mutex::new(EventRing::new())),
                notify: tokio::sync::Notify::new(),
                policy: Mutex::new(policy),
                model_policy: Mutex::new(None),
                map_policy: Mutex::new(None),
                counters: ExperienceCounters::default(),
                layers: Mutex::new(registry),
                tx: Mutex::new(Some(tx)),
                persist_ok: Mutex::new(true),
                pending_reset: Mutex::new(None),
                checkpoint_gate: Arc::new(CheckpointGate::new()),
                background: Mutex::new(None),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                model_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                checkpoint_delay_ms: std::sync::atomic::AtomicU64::new(0),
            }),
        };
        (rt, Some(rx))
    }

    /// Content-map-only state: layer descriptor/counters and map health exist, but the
    /// experience collector/worker, ring, checkpoint and policy stay off.
    #[must_use]
    fn map_surface_only() -> Self {
        let mut registry = LayerRegistry::new();
        insert_descriptors(&mut registry, false, false, false, true);
        Self {
            shared: Arc::new(ExperienceShared {
                enabled: false,
                heuristics: false,
                model: false,
                map: false,
                map_surface: true,
                scope: gorca_layer::HashedScopeKey::from_hmac_tag(0),
                state_dir: None,
                ring: None,
                notify: tokio::sync::Notify::new(),
                policy: Mutex::new(None),
                model_policy: Mutex::new(None),
                map_policy: Mutex::new(None),
                counters: ExperienceCounters::default(),
                layers: Mutex::new(registry),
                tx: Mutex::new(None),
                persist_ok: Mutex::new(false),
                pending_reset: Mutex::new(None),
                checkpoint_gate: Arc::new(CheckpointGate::new()),
                background: Mutex::new(None),
                #[cfg(test)]
                worker_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                model_fault: std::sync::atomic::AtomicU8::new(0),
                #[cfg(test)]
                checkpoint_delay_ms: std::sync::atomic::AtomicU64::new(0),
            }),
        }
    }

    /// Whether the experience worker/collector is active.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.shared.enabled
    }

    /// Whether the deterministic heuristics policy is effective.
    #[must_use]
    pub fn heuristics_enabled(&self) -> bool {
        self.shared.enabled && self.shared.heuristics
    }

    /// Whether the recurrent model flag is effective (`experience && experience_model`).
    #[must_use]
    pub fn model_enabled(&self) -> bool {
        self.shared.enabled && self.shared.model
    }

    /// Whether the experience map flag is effective (`experience && experience_map`).
    #[must_use]
    pub fn experience_map_enabled(&self) -> bool {
        self.shared.enabled && self.shared.map
    }

    /// Latest published experience-map generation, when one is ready.
    #[must_use]
    pub fn map_snapshot(&self) -> Option<Arc<ExperienceMapSnapshot>> {
        if !self.shared.enabled || !self.shared.map {
            return None;
        }
        self.shared
            .map_policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Publish an immutable experience-map generation and mark `map.experience` ready.
    pub(crate) fn publish_map_snapshot(
        &self,
        state: Arc<ExperienceMapState>,
        generation: u64,
    ) -> u64 {
        let generation = generation.max(1);
        *self
            .shared
            .map_policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::new(ExperienceMapSnapshot { generation, state }));
        let event = match self.layer_state(LAYER_MAP_EXPERIENCE) {
            Some(LayerState::Starting) => LayerEvent::InitReady { generation },
            Some(LayerState::Ready { .. }) => LayerEvent::RefreshDone,
            Some(LayerState::Degraded {
                serving: Some(old), ..
            }) => LayerEvent::RecoverReady {
                generation: generation.max(old.saturating_add(1)),
            },
            Some(LayerState::Degraded { serving: None, .. } | LayerState::Failed { .. }) => {
                LayerEvent::RecoverReady { generation }
            }
            Some(LayerState::Disabled | LayerState::Stopped) | None => return generation,
        };
        self.transition(LAYER_MAP_EXPERIENCE, event);
        generation
    }

    /// Clear any published experience-map snapshot (reset/failure without a serving map).
    pub(crate) fn clear_map_snapshot(&self) {
        *self
            .shared
            .map_policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Experience-map build/update failed or missed a deadline (previous snapshot kept serving).
    pub(crate) fn experience_map_layer_failed(&self, reason: DegradeCode) {
        let event = match self.layer_state(LAYER_MAP_EXPERIENCE) {
            Some(LayerState::Starting) => LayerEvent::InitFailed { reason },
            Some(LayerState::Ready { .. }) => LayerEvent::Fault { reason },
            Some(LayerState::Degraded { .. } | LayerState::Failed { .. }) => {
                LayerEvent::RetryFailed { reason }
            }
            Some(LayerState::Disabled | LayerState::Stopped) | None => return,
        };
        self.transition(LAYER_MAP_EXPERIENCE, event);
    }

    /// Experience-map fallback (too little data/degenerate): no snapshot, layer ready and empty.
    pub(crate) fn experience_map_layer_fallback(&self, generation: u64) {
        let generation = generation.max(1);
        *self
            .shared
            .map_policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let event = match self.layer_state(LAYER_MAP_EXPERIENCE) {
            Some(LayerState::Starting) => LayerEvent::InitReady { generation },
            Some(LayerState::Ready { .. }) => LayerEvent::RefreshDone,
            Some(LayerState::Degraded { serving: None, .. } | LayerState::Failed { .. }) => {
                LayerEvent::RecoverReady { generation }
            }
            Some(LayerState::Degraded { .. }) => LayerEvent::RecoverReady { generation },
            Some(LayerState::Disabled | LayerState::Stopped) | None => return,
        };
        self.transition(LAYER_MAP_EXPERIENCE, event);
    }

    /// The opaque scope tag of this runtime (text-free hash).
    #[must_use]
    pub fn scope(&self) -> gorca_layer::HashedScopeKey {
        self.shared.scope
    }

    /// Record one already privacy-gated event without awaiting (bounded ring, drop-oldest).
    /// Off runtime returns immediately without touching any allocation.
    pub fn note_event(&self, event: gorca_layer::ExpEvent) {
        if !self.shared.enabled {
            return;
        }
        let Some(ring) = &self.shared.ring else {
            return;
        };
        let mut ring = ring.lock().unwrap_or_else(PoisonError::into_inner);
        let dropped = ring.push(event);
        drop(ring);
        self.shared.counters.events.fetch_add(1, Ordering::Relaxed);
        if dropped {
            self.shared
                .counters
                .events_dropped
                .fetch_add(1, Ordering::Relaxed);
        }
        self.shared.notify.notify_one();
    }

    /// Test-only snapshot of waiting events in ring order (no mutation).
    #[cfg(test)]
    pub(crate) fn pending_events_snapshot(&self) -> Vec<gorca_layer::ExpEvent> {
        let Some(ring) = &self.shared.ring else {
            return Vec::new();
        };
        let ring = ring.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::with_capacity(ring.len());
        for i in 0..ring.len() {
            let at = (ring.head + i) % EVENT_RING_CAPACITY;
            if let Some(event) = &ring.slots[at] {
                out.push(event.clone());
            }
        }
        out
    }

    /// Number of events waiting in the bounded ring (tests/diagnostics).
    #[must_use]
    pub fn pending_events(&self) -> usize {
        self.shared.ring.as_ref().map_or(0, |r| {
            r.lock().unwrap_or_else(PoisonError::into_inner).len()
        })
    }

    /// Latest published heuristic store when the heuristics layer is serving; `None` before the
    /// first ready generation, when disabled, or when the checkpoint failed closed.
    #[must_use]
    pub fn policy_snapshot(&self) -> Option<Arc<HeuristicStore>> {
        if !self.heuristics_enabled() || !self.layer_serving(LAYER_EXPERIENCE_HEURISTICS) {
            return None;
        }
        self.shared
            .policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Latest published recurrent-model snapshot when the model layer is serving; `None` while
    /// disabled, cold (layer not ready), degraded after divergence or when the checkpoint failed
    /// closed.
    #[must_use]
    pub fn model_snapshot(&self) -> Option<Arc<ModelPolicy>> {
        if !self.model_enabled() || !self.layer_serving(LAYER_EXPERIENCE_MODEL) {
            return None;
        }
        self.shared
            .model_policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Current store snapshot for diagnostics (even while degraded), if any.
    #[must_use]
    pub fn store_snapshot(&self) -> Option<Arc<HeuristicStore>> {
        self.shared
            .policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Record one explicit suggestion query for diagnostics.
    pub fn note_predict_query(&self) {
        if self.shared.enabled {
            self.shared
                .counters
                .predict_queries
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Privacy revocation: drop pending events without touching published aggregates (the
    /// worker's scope checkpoint is only removed by an explicit reset).
    pub fn clear_pending_events(&self) {
        if let Some(ring) = &self.shared.ring {
            let mut ring = ring.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = ring.clear();
        }
        self.shared.notify.notify_one();
    }

    /// Map worker seam counters (0.8c fills builds/updates/bytes; 0.8e records fallbacks).
    pub fn note_map_build(&self) {
        self.shared
            .counters
            .map_builds
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_map_update(&self) {
        self.shared
            .counters
            .map_updates
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_map_failure(&self) {
        self.shared
            .counters
            .map_failures
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_map_bytes(&self, bytes: u64) {
        self.shared
            .counters
            .map_bytes
            .fetch_add(bytes, Ordering::Relaxed);
    }

    /// Replace the live accounted map-bytes gauge (content maps are RAM-only).
    pub fn set_map_bytes(&self, bytes: u64) {
        self.shared
            .counters
            .map_bytes
            .store(bytes, Ordering::Relaxed);
    }

    /// Content-map layer became ready at `generation` (idempotent; recovers degraded layers).
    pub(crate) fn map_layer_ready(&self, generation: u64) {
        let generation = generation.max(1);
        let event = match self.layer_state(LAYER_MAP_CONTENT) {
            Some(LayerState::Starting) => LayerEvent::InitReady { generation },
            Some(LayerState::Ready { .. }) => LayerEvent::RefreshDone,
            Some(LayerState::Degraded {
                serving: Some(old), ..
            }) => LayerEvent::RecoverReady {
                generation: generation.max(old.saturating_add(1)),
            },
            Some(LayerState::Degraded { serving: None, .. } | LayerState::Failed { .. }) => {
                LayerEvent::RecoverReady { generation }
            }
            Some(LayerState::Disabled | LayerState::Stopped) | None => return,
        };
        self.transition(LAYER_MAP_CONTENT, event);
    }

    /// Content-map layer failed or missed a deadline; a previous ready generation is retained
    /// as `serving` where the layer state machine allows it.
    pub(crate) fn map_layer_failed(&self, reason: DegradeCode) {
        let event = match self.layer_state(LAYER_MAP_CONTENT) {
            Some(LayerState::Starting) => LayerEvent::InitFailed { reason },
            Some(LayerState::Ready { .. }) => LayerEvent::Fault { reason },
            Some(LayerState::Degraded { .. } | LayerState::Failed { .. }) => {
                LayerEvent::RetryFailed { reason }
            }
            Some(LayerState::Disabled | LayerState::Stopped) | None => return,
        };
        self.transition(LAYER_MAP_CONTENT, event);
    }

    /// Privacy revocation drops the map layer to degraded/revoked with no serving generation.
    pub(crate) fn map_layer_revoked(&self) {
        match self.layer_state(LAYER_MAP_CONTENT) {
            Some(
                LayerState::Starting
                | LayerState::Ready { .. }
                | LayerState::Degraded { .. }
                | LayerState::Failed { .. },
            ) => {
                self.transition(LAYER_MAP_CONTENT, LayerEvent::Revoked);
            }
            Some(LayerState::Disabled | LayerState::Stopped) | None => {}
        }
    }

    /// Whether the content-map flag is effective (gate and diagnostics only in 0.8e).
    #[must_use]
    pub fn map_surface_enabled(&self) -> bool {
        self.shared.map_surface
    }

    /// Reset aggregates and cancel work; deletes the current scope checkpoint (or all scopes
    /// when `all`). Returns false when the experience layer is off.
    pub fn reset(&self, all: bool) -> bool {
        !matches!(
            self.request_reset(all),
            ResetDispatch::Unavailable | ResetDispatch::Failed
        )
    }

    /// Request a reset and report whether confirmation must arrive asynchronously from the
    /// worker. With a checkpoint directory the worker reports `ResetOutcome`; in-memory-only
    /// resets complete synchronously.
    pub fn request_reset(&self, all: bool) -> ResetDispatch {
        if !self.shared.enabled {
            return ResetDispatch::Unavailable;
        }
        if let Some(ring) = &self.shared.ring {
            let mut ring = ring.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = ring.clear();
        }
        if self.shared.heuristics {
            let fresh = Arc::new(HeuristicStore::new(self.shared.scope, current_day()));
            *self
                .shared
                .policy
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(fresh);
        }
        if self.shared.model {
            *self
                .shared
                .model_policy
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }
        if self.shared.map {
            *self
                .shared
                .map_policy
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }
        {
            let mut pending = self
                .shared
                .pending_reset
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *pending = Some(pending.unwrap_or(false) || all);
        }
        let tx = self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if tx.is_none() {
            return if self.shared.state_dir.is_some() {
                ResetDispatch::Failed
            } else {
                ResetDispatch::Complete
            };
        }
        self.shared.notify.notify_one();
        if self.shared.state_dir.is_some() {
            ResetDispatch::Pending
        } else {
            ResetDispatch::Complete
        }
    }

    /// Ask the worker to save its aggregates now.
    pub fn request_save(&self) {
        if !self.shared.enabled {
            return;
        }
        let tx = self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(tx) = tx {
            let _ = tx.try_send(ExperienceRequest::Save);
        }
        self.shared.notify.notify_one();
    }

    /// Internal/test seam: schedule one recurrent-model training batch now (no user command).
    pub fn request_train(&self) {
        if !self.shared.enabled || !(self.shared.model || self.shared.map) {
            return;
        }
        let tx = self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(tx) = tx {
            let _ = tx.try_send(ExperienceRequest::Train);
        }
        self.shared.notify.notify_one();
    }

    /// Wait until the worker has processed all earlier queued commands (bounded). Tests and
    /// shutdown paths only; never called on the Reader key→speech path.
    pub async fn flush(&self, deadline: Duration) -> bool {
        if !self.shared.enabled {
            return true;
        }
        let (ack, rx) = tokio::sync::oneshot::channel();
        let tx = self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(tx) = tx else {
            return false;
        };
        let wait = async {
            if tx.send(ExperienceRequest::Barrier(ack)).await.is_err() {
                return false;
            }
            matches!(rx.await, Ok(()))
        };
        matches!(tokio::time::timeout(deadline, wait).await, Ok(true))
    }

    /// Install the Reader background lane used for asynchronous reset outcomes.
    pub(crate) fn set_background_sender(
        &self,
        tx: Option<mpsc::Sender<crate::reader::BackgroundMsg>>,
    ) {
        *self
            .shared
            .background
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = tx;
    }

    /// Replace the command sender after a supervised worker restart.
    pub(crate) fn install_sender(&self, tx: Option<mpsc::Sender<ExperienceRequest>>) {
        *self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = tx;
    }

    /// Current layer registry health (deterministic order).
    #[must_use]
    pub fn layer_health(&self) -> LayerHealth {
        self.shared
            .layers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .health()
    }

    /// State name of one layer id, for diagnostics/tests.
    #[must_use]
    pub fn layer_state_name(&self, id: &'static str) -> &'static str {
        let Ok(id) = LayerId::new(id) else {
            return "unknown";
        };
        self.shared
            .layers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .state(&id)
            .map_or("absent", LayerState::name)
    }

    fn layer_serving(&self, id: &'static str) -> bool {
        let Ok(id) = LayerId::new(id) else {
            return false;
        };
        self.shared
            .layers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .state(&id)
            .is_some_and(LayerState::is_serving)
    }

    /// Apply one state-machine event to a registered layer; errors are ignored only for
    /// absent/disabled layers (diagnostics state is best effort, never fatal).
    pub(crate) fn transition(&self, id: &'static str, event: LayerEvent) {
        let Ok(id) = LayerId::new(id) else {
            return;
        };
        let mut registry = self
            .shared
            .layers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Err(e) = registry.apply(&id, event) {
            tracing::debug!(layer = id.as_str(), error = %e, "experience layer transition");
        }
    }

    /// Current state of one layer.
    pub(crate) fn layer_state(&self, id: &'static str) -> Option<LayerState> {
        let Ok(id) = LayerId::new(id) else {
            return None;
        };
        self.shared
            .layers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .state(&id)
    }

    /// Counters snapshot.
    #[must_use]
    pub fn counters(&self) -> ExperienceCountersSnapshot {
        self.shared.counters.snapshot()
    }

    /// Diagnostics lines for `gorca ctl status` and `counters.toml [extra]`: `exp_*` and
    /// map/layer counts only, never content or keys.
    #[must_use]
    pub fn counters_extra(&self) -> String {
        use std::fmt::Write as _;
        let c = self.counters();
        let mut out = format!(
            "exp_events = {}\nexp_events_dropped = {}\nexp_heuristic_updates = {}\nexp_model_steps = {}\nexp_model_rollbacks = {}\nexp_checkpoint_saves = {}\nexp_checkpoint_loads = {}\nexp_checkpoint_failures = {}\nexp_checkpoint_bytes = {}\nexp_predict_queries = {}\nmap_builds = {}\nmap_updates = {}\nmap_failures = {}\nmap_bytes = {}\n",
            c.events,
            c.events_dropped,
            c.heuristic_updates,
            c.model_steps,
            c.model_rollbacks,
            c.checkpoint_saves,
            c.checkpoint_loads,
            c.checkpoint_failures,
            c.checkpoint_bytes,
            c.predict_queries,
            c.map_builds,
            c.map_updates,
            c.map_failures,
            c.map_bytes,
        );
        let _ = writeln!(
            out,
            "exp_layer_experience_heuristics = {}",
            self.layer_state_name(LAYER_EXPERIENCE_HEURISTICS)
        );
        let _ = writeln!(
            out,
            "exp_layer_experience_model = {}",
            self.layer_state_name(LAYER_EXPERIENCE_MODEL)
        );
        let _ = writeln!(
            out,
            "exp_layer_content_map = {}",
            self.layer_state_name(LAYER_MAP_CONTENT)
        );
        let _ = writeln!(
            out,
            "exp_layer_experience_map = {}",
            self.layer_state_name(LAYER_MAP_EXPERIENCE)
        );
        out
    }

    /// Shared state for the worker.
    pub(crate) fn shared(&self) -> Arc<ExperienceShared> {
        Arc::clone(&self.shared)
    }

    /// Build a runtime from a shared state (supervisor/worker tests).
    pub(crate) fn from_shared(shared: Arc<ExperienceShared>) -> Self {
        Self { shared }
    }

    #[cfg(test)]
    pub(crate) fn inject_worker_fault(&self, code: u8) {
        self.shared.worker_fault.store(code, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn inject_model_fault(&self, code: u8) {
        self.shared.model_fault.store(code, Ordering::Relaxed);
    }

    /// Test-only delay applied inside the checkpoint blocking writer before staging.
    #[cfg(test)]
    pub(crate) fn inject_checkpoint_delay_ms(&self, ms: u64) {
        self.shared.checkpoint_delay_ms.store(ms, Ordering::Relaxed);
    }

    /// Test-only: publish a recurrent-model snapshot and mark the model layer ready.
    #[cfg(test)]
    pub(crate) fn test_publish_model(&self, policy: ModelPolicy) {
        if !self.model_enabled() {
            return;
        }
        *self
            .shared
            .model_policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(policy));
        match self.layer_state(LAYER_EXPERIENCE_MODEL) {
            Some(LayerState::Starting) => {
                self.transition(
                    LAYER_EXPERIENCE_MODEL,
                    LayerEvent::InitReady { generation: 1 },
                );
            }
            Some(LayerState::Degraded { serving, .. }) => {
                let next = serving.map_or(1, |g| g.saturating_add(1));
                self.transition(
                    LAYER_EXPERIENCE_MODEL,
                    LayerEvent::RecoverReady { generation: next },
                );
            }
            Some(LayerState::Disabled) => {
                self.transition(LAYER_EXPERIENCE_MODEL, LayerEvent::Enable);
                self.transition(
                    LAYER_EXPERIENCE_MODEL,
                    LayerEvent::InitReady { generation: 1 },
                );
            }
            Some(LayerState::Ready { .. } | LayerState::Failed { .. } | LayerState::Stopped)
            | None => {}
        }
    }

    /// Test-only: publish aggregates directly and mark the heuristics layer ready.
    #[cfg(test)]
    pub(crate) fn test_publish_store(&self, store: HeuristicStore) {
        if !self.heuristics_enabled() {
            return;
        }
        *self
            .shared
            .policy
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(store));
        if matches!(
            self.layer_state(LAYER_EXPERIENCE_HEURISTICS),
            Some(LayerState::Starting | LayerState::Degraded { .. } | LayerState::Disabled)
        ) {
            let next_gen = self
                .layer_state(LAYER_EXPERIENCE_HEURISTICS)
                .and_then(LayerState::serving_generation)
                .map_or(1, |g| g.saturating_add(1));
            if matches!(
                self.layer_state(LAYER_EXPERIENCE_HEURISTICS),
                Some(LayerState::Disabled)
            ) {
                self.transition(LAYER_EXPERIENCE_HEURISTICS, LayerEvent::Enable);
            }
            if matches!(
                self.layer_state(LAYER_EXPERIENCE_HEURISTICS),
                Some(LayerState::Degraded { .. })
            ) {
                self.transition(
                    LAYER_EXPERIENCE_HEURISTICS,
                    LayerEvent::RecoverReady {
                        generation: next_gen,
                    },
                );
            } else {
                self.transition(
                    LAYER_EXPERIENCE_HEURISTICS,
                    LayerEvent::InitReady {
                        generation: next_gen,
                    },
                );
            }
        }
    }
}

fn prepare_state_dir(dir: &std::path::Path) -> Result<(InstallKey, PathBuf), ExpError> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let key = InstallKey::load_or_create(&dir.join("install.key"))?;
    Ok((key, dir.to_path_buf()))
}

#[allow(clippy::fn_params_excessive_bools)]
fn insert_descriptors(
    registry: &mut LayerRegistry,
    heuristics: bool,
    model: bool,
    map: bool,
    map_surface: bool,
) {
    let Ok(id) = LayerId::new(LAYER_EXPERIENCE_HEURISTICS) else {
        return;
    };
    let state = if heuristics {
        LayerState::Starting
    } else {
        LayerState::Disabled
    };
    let descriptor = LayerDescriptor {
        id: id.clone(),
        kind: LayerKind::Experience,
        impl_version: (1, 0),
        contracts: vec![EXP_V1],
        capabilities: Capabilities(
            capability::QUERY
                | capability::UPDATE
                | capability::EXPLAIN
                | capability::RESET
                | capability::PERSIST,
        ),
        privacy: Some(PrivacyClass::Secret),
        replaceable: true,
        budgets: LayerBudgets::experience_heuristics(),
    };
    if let Err(e) = registry.insert_with_state(descriptor, state) {
        tracing::warn!(layer = id.as_str(), error = %e, "experience layer registration");
    }

    let Ok(id) = LayerId::new(LAYER_EXPERIENCE_MODEL) else {
        return;
    };
    let descriptor = LayerDescriptor {
        id: id.clone(),
        kind: LayerKind::Experience,
        impl_version: (1, 0),
        contracts: vec![EXP_V2],
        capabilities: Capabilities(
            capability::QUERY
                | capability::UPDATE
                | capability::EXPLAIN
                | capability::LEARNED
                | capability::PERSIST,
        ),
        privacy: Some(PrivacyClass::Secret),
        replaceable: true,
        budgets: LayerBudgets::experience_model(),
    };
    // Starting until the worker initializes or restores the model state (0.9a).
    let state = if model {
        LayerState::Starting
    } else {
        LayerState::Disabled
    };
    if registry.insert_with_state(descriptor, state).is_err() {
        tracing::warn!("experience model layer registration failed");
    }

    let Ok(id) = LayerId::new(LAYER_MAP_CONTENT) else {
        return;
    };
    let descriptor = LayerDescriptor {
        id: id.clone(),
        kind: LayerKind::Map,
        impl_version: (1, 0),
        contracts: vec![MAP_V1],
        capabilities: Capabilities(
            capability::QUERY
                | capability::BUILD
                | capability::UPDATE
                | capability::MAP
                | capability::EXPLAIN
                | capability::RESET,
        ),
        privacy: Some(PrivacyClass::Secret),
        replaceable: true,
        budgets: LayerBudgets::content_map(),
    };
    // The content map is RAM-only: no PERSIST capability; Starting until the worker publishes
    // its first generation (0.8c).
    let state = if map_surface {
        LayerState::Starting
    } else {
        LayerState::Disabled
    };
    if registry.insert_with_state(descriptor, state).is_err() {
        tracing::warn!("content map layer registration failed");
    }

    let Ok(id) = LayerId::new(LAYER_MAP_EXPERIENCE) else {
        return;
    };
    let descriptor = LayerDescriptor {
        id: id.clone(),
        kind: LayerKind::Map,
        impl_version: (1, 0),
        contracts: vec![MAP_V1],
        capabilities: Capabilities(
            capability::QUERY
                | capability::BUILD
                | capability::UPDATE
                | capability::MAP
                | capability::RESET
                | capability::PERSIST,
        ),
        privacy: Some(PrivacyClass::Secret),
        replaceable: true,
        budgets: LayerBudgets::content_map(),
    };
    let state = if map {
        LayerState::Starting
    } else {
        LayerState::Disabled
    };
    if registry.insert_with_state(descriptor, state).is_err() {
        tracing::warn!("experience map layer registration failed");
    }
}
