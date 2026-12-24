// SPDX-License-Identifier: GPL-3.0-or-later
//! Core content-map runtime: bounded cache (one active map per scope, <= 2 MiB each), layer
//! health/counters and the request channel to the supervised map worker.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_config::ExperimentalSettings;
use gorca_graph::GraphScope;
use gorca_layer::DegradeCode;
use gorca_map::{MapFallback, SomMap};
use gorca_rt::mpsc;

use crate::experience::ExperienceRuntime;
use crate::representation::{RelatedIndex, RelatedKey, ScopeNodeRef};

/// Content map build deadline (ADR-0039 §3.4): 2 s.
pub const MAP_BUILD_DEADLINE: Duration = Duration::from_millis(2000);
/// Content map update deadline (anchored path; rebuilds keep the build deadline).
pub const MAP_UPDATE_DEADLINE: Duration = Duration::from_millis(200);
/// Debounce for mutation updates (latest-wins at the cache).
pub const MAP_DEBOUNCE: Duration = Duration::from_millis(500);
/// Bounded request queue between Reader/representation and the map worker.
pub const MAP_REQUEST_QUEUE: usize = 16;
/// Per-map accounted RAM bound (ADR-0039 §5.2): 2 MiB.
pub const MAP_MAX_BYTES: usize = gorca_map::MAX_MAP_BYTES;
/// Aggregate cache bound for a few active scopes: 8 MiB (at most four maps).
pub const MAP_CACHE_BUDGET: usize = 8 * 1024 * 1024;
const MAX_CACHED_SCOPES: usize = 4;

/// One immutable RAM-only content map generation. No text, labels, keys or vectors beyond the
/// pure SOM state; live labels are resolved by the chooser from the live snapshot.
#[derive(Clone)]
pub struct MapSnapshot {
    pub(crate) key: RelatedKey,
    pub(crate) generation: u64,
    pub(crate) map: Arc<SomMap>,
    pub(crate) targets: Arc<[ScopeNodeRef]>,
    pub(crate) update_stats: Option<gorca_map::UpdateStats>,
}

impl std::fmt::Debug for MapSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapSnapshot")
            .field("scope", &self.key.scope)
            .field("revision", &self.key.revision)
            .field("generation", &self.generation)
            .field("cells", &self.map.cell_count())
            .field("items", &self.map.item_count())
            .field("bytes", &self.bytes())
            .finish_non_exhaustive()
    }
}

impl MapSnapshot {
    /// Cell id of a live review target, when it is a member of this map generation.
    #[must_use]
    pub fn cell_of_target(
        &self,
        node: crate::review::cursor::ReviewNode,
    ) -> Option<gorca_map::CellId> {
        let index = self.targets.iter().position(|target| target.node == node)?;
        self.map.cell_of(index)
    }

    /// Accounted bytes (map + aligned target references + metadata) against the 2 MiB budget.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.map
            .estimated_bytes()
            .saturating_add(
                self.targets
                    .len()
                    .saturating_mul(std::mem::size_of::<ScopeNodeRef>()),
            )
            .saturating_add(std::mem::size_of::<Self>())
    }

    /// Targets in map item order.
    #[must_use]
    pub fn target(&self, item: u32) -> Option<ScopeNodeRef> {
        self.targets.get(usize::try_from(item).ok()?).copied()
    }

    /// Pure SOM surface.
    #[must_use]
    pub fn map(&self) -> &SomMap {
        &self.map
    }

    /// Shared pure SOM surface.
    #[must_use]
    pub fn map_arc(&self) -> Arc<SomMap> {
        Arc::clone(&self.map)
    }

    /// Targets in map item order (same order as `map().cell_members()`).
    #[must_use]
    pub fn targets(&self) -> &[ScopeNodeRef] {
        &self.targets
    }

    /// Generation of this immutable snapshot.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of cells.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.map.cell_count()
    }

    /// Counts of the anchored update that produced this generation (`None` for a full build).
    #[must_use]
    pub const fn update_stats(&self) -> Option<gorca_map::UpdateStats> {
        self.update_stats
    }
}

/// Lookup result for one scope/key.
#[derive(Clone, Debug)]
pub enum MapLookup {
    /// A ready generation (possibly the previous serving generation while updating).
    Ready(Arc<MapSnapshot>),
    /// A build is in flight and no serving generation exists yet.
    Pending,
    /// The trained data fell back explicitly (empty/small/degenerate/few cells).
    Fallback(MapFallback),
    /// The last build failed and no serving generation exists.
    Failed,
    /// No entry for this key (never built or scope dropped).
    Missing,
    /// The map runtime is disabled.
    Disabled,
}

/// Kind of map job (updates share the latest-wins cache and serving semantics).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum MapRequestKind {
    Build,
    Update,
}

/// One build request (bounded queue).
#[derive(Clone)]
pub struct MapRequest {
    pub(crate) job: u64,
    pub(crate) key: RelatedKey,
    pub(crate) index: Arc<RelatedIndex>,
    pub(crate) kind: MapRequestKind,
    pub(crate) deadline: Instant,
    pub(crate) debounce_until: Option<Instant>,
    pub(crate) cancel: Arc<AtomicBool>,
}

impl std::fmt::Debug for MapRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapRequest")
            .field("job", &self.job)
            .field("scope", &self.key.scope)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

enum MapEntryState {
    Building {
        job: u64,
        cancel: Arc<AtomicBool>,
        serving: Option<Arc<MapSnapshot>>,
    },
    Ready(Arc<MapSnapshot>),
    Fallback(MapFallback),
    Failed {
        serving: Option<Arc<MapSnapshot>>,
    },
}

struct MapEntry {
    key: RelatedKey,
    state: MapEntryState,
    tick: u64,
}

impl MapEntry {
    fn bytes(&self) -> usize {
        match &self.state {
            MapEntryState::Building { serving, .. } | MapEntryState::Failed { serving } => {
                serving.as_ref().map_or(0, |s| s.bytes())
            }
            MapEntryState::Ready(snapshot) => snapshot.bytes(),
            MapEntryState::Fallback(_) => 0,
        }
    }

    fn serving(&self) -> Option<Arc<MapSnapshot>> {
        match &self.state {
            MapEntryState::Building { serving, .. } | MapEntryState::Failed { serving } => {
                serving.clone()
            }
            MapEntryState::Ready(snapshot) => Some(Arc::clone(snapshot)),
            MapEntryState::Fallback(_) => None,
        }
    }
}

#[derive(Default)]
struct MapCache {
    entries: HashMap<GraphScope, MapEntry>,
    bytes: usize,
    tick: u64,
}

impl MapCache {
    fn recompute_bytes(&mut self) {
        self.bytes = self
            .entries
            .values()
            .map(MapEntry::bytes)
            .fold(0usize, usize::saturating_add);
    }

    fn evict_to_budget(&mut self, keep_scope: GraphScope) {
        loop {
            if self.entries.len() <= MAX_CACHED_SCOPES && self.bytes <= MAP_CACHE_BUDGET {
                return;
            }
            let victim = self
                .entries
                .iter()
                .filter(|(scope, _)| **scope != keep_scope)
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(scope, _)| *scope);
            let Some(scope) = victim else {
                return;
            };
            if let Some(entry) = self.entries.remove(&scope)
                && let MapEntryState::Building { cancel, .. } = entry.state
            {
                cancel.store(true, Ordering::Relaxed);
            }
            self.recompute_bytes();
        }
    }
}

struct MapShared {
    enabled: bool,
    cache: Mutex<MapCache>,
    experience: ExperienceRuntime,
    tx: Mutex<Option<mpsc::Sender<MapRequest>>>,
    next_job: AtomicU64,
    next_generation: AtomicU64,
    #[cfg(test)]
    worker_fault: AtomicU32,
}

/// Cloneable content map runtime (Reader/worker share).
#[derive(Clone)]
pub struct MapRuntime {
    shared: Arc<MapShared>,
}

impl std::fmt::Debug for MapRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapRuntime")
            .field("enabled", &self.shared.enabled)
            .field("jobs", &self.shared.next_job.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl MapRuntime {
    /// Disabled runtime: no cache entries, no worker, no channel.
    #[must_use]
    pub fn off() -> Self {
        Self {
            shared: Arc::new(MapShared {
                enabled: false,
                cache: Mutex::new(MapCache::default()),
                experience: ExperienceRuntime::off(),
                tx: Mutex::new(None),
                next_job: AtomicU64::new(0),
                next_generation: AtomicU64::new(0),
                #[cfg(test)]
                worker_fault: AtomicU32::new(0),
            }),
        }
    }

    /// Build from effective experimental settings and the shared experience runtime (which owns
    /// the map layer descriptor/counters). Returns `(runtime, receiver)`; the receiver is `Some`
    /// only when the content map is effective and the caller must spawn the worker.
    #[must_use]
    pub fn from_experimental(
        settings: &ExperimentalSettings,
        experience: ExperienceRuntime,
    ) -> (Self, Option<mpsc::Receiver<MapRequest>>) {
        let enabled = settings.map_surface_effective();
        let (tx, rx) = if enabled {
            let (tx, rx) = mpsc::channel(MAP_REQUEST_QUEUE);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        (
            Self {
                shared: Arc::new(MapShared {
                    enabled,
                    cache: Mutex::new(MapCache::default()),
                    experience,
                    tx: Mutex::new(tx),
                    next_job: AtomicU64::new(0),
                    next_generation: AtomicU64::new(0),
                    #[cfg(test)]
                    worker_fault: AtomicU32::new(0),
                }),
            },
            rx,
        )
    }

    /// Whether the content map runtime is enabled.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.shared.enabled
    }

    pub(crate) fn experience(&self) -> &ExperienceRuntime {
        &self.shared.experience
    }

    pub(crate) fn next_generation(&self) -> u64 {
        self.shared
            .next_generation
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    }

    /// Replace the worker sender after a supervised restart.
    pub(crate) fn install_sender(&self, tx: Option<mpsc::Sender<MapRequest>>) {
        *self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = tx;
    }

    /// Look up a ready generation for `key` without touching the worker.
    #[must_use]
    pub fn lookup(&self, key: &RelatedKey) -> MapLookup {
        if !self.shared.enabled {
            return MapLookup::Disabled;
        }
        let cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = cache.entries.get(&key.scope) else {
            return MapLookup::Missing;
        };
        if entry.key != *key {
            return MapLookup::Missing;
        }
        match &entry.state {
            MapEntryState::Building { serving, .. } => match serving {
                Some(snapshot) => MapLookup::Ready(Arc::clone(snapshot)),
                None => MapLookup::Pending,
            },
            MapEntryState::Ready(snapshot) => MapLookup::Ready(Arc::clone(snapshot)),
            MapEntryState::Fallback(reason) => MapLookup::Fallback(*reason),
            MapEntryState::Failed { serving } => match serving {
                Some(snapshot) => MapLookup::Ready(Arc::clone(snapshot)),
                None => MapLookup::Failed,
            },
        }
    }

    /// Queue a build/update for `key` from an already-built content index. Never blocks; returns
    /// false when disabled, duplicate, shape-incompatible or the bounded queue is full.
    pub fn request(&self, key: RelatedKey, index: Arc<RelatedIndex>) -> bool {
        let deadline = Instant::now() + MAP_BUILD_DEADLINE;
        self.request_at(key, index, deadline, None)
    }

    /// Test-only: queue with an explicit deadline (deadline/cancellation worker tests).
    #[cfg(test)]
    pub(crate) fn request_with_deadline(
        &self,
        key: RelatedKey,
        index: Arc<RelatedIndex>,
        deadline: Instant,
    ) -> bool {
        self.request_at(key, index, deadline, None)
    }

    fn request_at(
        &self,
        key: RelatedKey,
        index: Arc<RelatedIndex>,
        deadline: Instant,
        force_update: Option<bool>,
    ) -> bool {
        if !self.shared.enabled || !index.is_content() || index.key != key {
            return false;
        }
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        let previous = cache.entries.remove(&key.scope);
        let mut serving: Option<Arc<MapSnapshot>> = None;
        let mut is_update = false;
        if let Some(old) = previous {
            if old.key == key {
                match &old.state {
                    MapEntryState::Building { .. }
                    | MapEntryState::Ready(_)
                    | MapEntryState::Fallback(_) => {
                        cache.entries.insert(key.scope, old);
                        return false;
                    }
                    MapEntryState::Failed { serving: None } => {
                        // Explicit retry after a failure with no serving generation.
                    }
                    MapEntryState::Failed { serving: Some(_) } => {
                        serving = old.serving();
                        is_update = true;
                    }
                }
            } else {
                serving = old.serving();
                is_update = serving.is_some();
            }
            if let MapEntryState::Building { cancel, .. } = &old.state {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        let job = self
            .shared
            .next_job
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let kind = match force_update {
            Some(true) => MapRequestKind::Update,
            None if is_update => MapRequestKind::Update,
            Some(false) | None => MapRequestKind::Build,
        };
        let now = Instant::now();
        let (deadline, debounce_until) = if kind == MapRequestKind::Update {
            let debounce_until = now + MAP_DEBOUNCE;
            let compute_deadline = debounce_until + MAP_UPDATE_DEADLINE;
            (deadline.min(compute_deadline), Some(debounce_until))
        } else {
            (deadline, None)
        };
        cache.entries.insert(
            key.scope,
            MapEntry {
                key,
                state: MapEntryState::Building {
                    job,
                    cancel: Arc::clone(&cancel),
                    serving,
                },
                tick,
            },
        );
        cache.evict_to_budget(key.scope);
        cache.recompute_bytes();
        self.shared
            .experience
            .set_map_bytes(u64::try_from(cache.bytes).unwrap_or(u64::MAX));
        let request = MapRequest {
            job,
            key,
            index,
            kind,
            deadline,
            debounce_until,
            cancel,
        };
        let tx = self
            .shared
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(tx) = tx else {
            self.fail_building(&mut cache, key, job, DegradeCode::Unavailable);
            return false;
        };
        if tx.try_send(request).is_err() {
            self.fail_building(&mut cache, key, job, DegradeCode::Unavailable);
            return false;
        }
        true
    }

    /// Mark the current build for `key` failed, keeping any serving generation.
    fn fail_building(&self, cache: &mut MapCache, key: RelatedKey, job: u64, reason: DegradeCode) {
        let Some(entry) = cache.entries.get_mut(&key.scope) else {
            return;
        };
        if entry.key != key {
            return;
        }
        let serving = match &entry.state {
            MapEntryState::Building {
                job: building_job,
                serving,
                ..
            } if *building_job == job => serving.clone(),
            MapEntryState::Building { .. }
            | MapEntryState::Ready(_)
            | MapEntryState::Fallback(_)
            | MapEntryState::Failed { .. } => return,
        };
        entry.state = MapEntryState::Failed { serving };
        cache.recompute_bytes();
        self.shared
            .experience
            .set_map_bytes(u64::try_from(cache.bytes).unwrap_or(u64::MAX));
        self.shared.experience.note_map_failure();
        self.shared.experience.map_layer_failed(reason);
    }

    /// Complete one ready build (called by the worker; stale jobs are ignored).
    pub(crate) fn complete_ready(
        &self,
        job: u64,
        key: RelatedKey,
        snapshot: Arc<MapSnapshot>,
        kind: MapRequestKind,
    ) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = cache.entries.get_mut(&key.scope) else {
            return;
        };
        if entry.key != key
            || !matches!(
                &entry.state,
                MapEntryState::Building { job: current, .. } if *current == job
            )
        {
            return;
        }
        if snapshot.bytes() > MAP_MAX_BYTES {
            self.fail_building(&mut cache, key, job, DegradeCode::Unavailable);
            return;
        }
        let generation = snapshot.generation;
        entry.state = MapEntryState::Ready(snapshot);
        cache.recompute_bytes();
        cache.evict_to_budget(key.scope);
        cache.recompute_bytes();
        self.shared
            .experience
            .set_map_bytes(u64::try_from(cache.bytes).unwrap_or(u64::MAX));
        match kind {
            MapRequestKind::Build => self.shared.experience.note_map_build(),
            MapRequestKind::Update => self.shared.experience.note_map_update(),
        }
        self.shared.experience.map_layer_ready(generation);
    }

    /// Complete one explicit fallback (empty/small/degenerate/few cells).
    pub(crate) fn complete_fallback(
        &self,
        job: u64,
        key: RelatedKey,
        reason: MapFallback,
        kind: MapRequestKind,
    ) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = cache.entries.get_mut(&key.scope) else {
            return;
        };
        if entry.key != key
            || !matches!(
                &entry.state,
                MapEntryState::Building { job: current, .. } if *current == job
            )
        {
            return;
        }
        entry.state = MapEntryState::Fallback(reason);
        cache.recompute_bytes();
        self.shared
            .experience
            .set_map_bytes(u64::try_from(cache.bytes).unwrap_or(u64::MAX));
        match kind {
            MapRequestKind::Build => self.shared.experience.note_map_build(),
            MapRequestKind::Update => self.shared.experience.note_map_update(),
        }
        let generation = self.next_generation();
        self.shared.experience.map_layer_ready(generation);
    }

    /// Complete one failed/timed-out/cancelled build (worker path; stale jobs ignored).
    pub(crate) fn complete_failure(&self, job: u64, key: RelatedKey, reason: DegradeCode) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.fail_building(&mut cache, key, job, reason);
    }

    /// Fail every in-flight build after a worker panic/restart, retaining serving snapshots.
    pub(crate) fn abort_inflight(&self, reason: DegradeCode) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let scopes: Vec<GraphScope> = cache
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry.state, MapEntryState::Building { .. }))
            .map(|(scope, _)| *scope)
            .collect();
        for scope in scopes {
            if let Some(entry) = cache.entries.get_mut(&scope)
                && let MapEntryState::Building {
                    cancel, serving, ..
                } = &entry.state
            {
                cancel.store(true, Ordering::Relaxed);
                let serving = serving.clone();
                entry.state = MapEntryState::Failed { serving };
                self.shared.experience.note_map_failure();
            }
        }
        cache.recompute_bytes();
        self.shared
            .experience
            .set_map_bytes(u64::try_from(cache.bytes).unwrap_or(u64::MAX));
        self.shared.experience.map_layer_failed(reason);
    }

    /// Drop cached maps for one closed scope (cancels its in-flight build).
    pub fn drop_scope(&self, scope: GraphScope) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.entries.remove(&scope)
            && let MapEntryState::Building { cancel, .. } = entry.state
        {
            cancel.store(true, Ordering::Relaxed);
        }
        cache.recompute_bytes();
        self.shared
            .experience
            .set_map_bytes(u64::try_from(cache.bytes).unwrap_or(u64::MAX));
    }

    /// Drop all cached maps (privacy revocation / app gone / reset): cancel in-flight jobs.
    pub fn clear(&self) {
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (_, entry) in cache.entries.drain() {
            if let MapEntryState::Building { cancel, .. } = entry.state {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        cache.recompute_bytes();
        self.shared.experience.set_map_bytes(0);
    }

    /// Privacy revocation: cancel in-flight jobs, drop cache and degrade the layer.
    pub(crate) fn revoked(&self) {
        self.clear();
        if self.shared.enabled {
            self.shared.experience.map_layer_revoked();
        }
    }

    /// Test-only: install a ready snapshot directly in the cache.
    #[cfg(test)]
    pub(crate) fn test_install(&self, snapshot: Arc<MapSnapshot>) {
        let key = snapshot.key;
        let generation = snapshot.generation;
        let mut cache = self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.tick = cache.tick.saturating_add(1);
        let tick = cache.tick;
        cache.entries.insert(
            key.scope,
            MapEntry {
                key,
                state: MapEntryState::Ready(snapshot),
                tick,
            },
        );
        cache.recompute_bytes();
        let bytes = u64::try_from(cache.bytes).unwrap_or(u64::MAX);
        drop(cache);
        self.shared.experience.set_map_bytes(bytes);
        self.shared.experience.map_layer_ready(generation);
    }

    /// Test-only: total accounted bytes of the cache.
    #[cfg(test)]
    pub(crate) fn cached_bytes(&self) -> usize {
        self.shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
    }

    /// Test-only: inject one worker panic for supervisor tests.
    #[cfg(test)]
    pub(crate) fn inject_worker_fault(&self) {
        self.shared.worker_fault.fetch_add(1, Ordering::Relaxed);
    }

    /// Test-only: consume a pending injected fault (panics in the worker).
    #[cfg(test)]
    pub(crate) fn take_worker_fault(&self) -> bool {
        self.shared.worker_fault.swap(0, Ordering::Relaxed) > 0
    }
}

/// Test-only: build a `MapSnapshot` around a pure SOM map and targets.
#[cfg(test)]
pub(crate) fn test_snapshot(
    key: RelatedKey,
    generation: u64,
    map: SomMap,
    targets: Vec<ScopeNodeRef>,
) -> Arc<MapSnapshot> {
    Arc::new(MapSnapshot {
        key,
        generation,
        map: Arc::new(map),
        targets: Arc::from(targets),
        update_stats: None,
    })
}
