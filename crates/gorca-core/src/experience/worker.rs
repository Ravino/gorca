// SPDX-License-Identifier: GPL-3.0-or-later
//! Single supervised experience worker (ADR-0039 §4.2, §4.4): drains the bounded event ring,
//! applies `exp.heur.v1` aggregates, publishes immutable policy snapshots, loads/saves private
//! checkpoints on blocking threads under deadlines and deletes them on reset.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gorca_exp::{
    ExpError, HeuristicStore, PurgeReport, decode_exp_v1, encode_exp_v1, purge_all_checkpoints,
    purge_checkpoint_file, read_checkpoint_file, write_checkpoint_file,
};
use gorca_layer::{DegradeCode, ExpCheckpointMeta, LayerEvent, LayerState};
use gorca_rt::{CancellationToken, mpsc};

use super::runtime::{
    CHECKPOINT_IO_DEADLINE, CHECKPOINT_SAVE_INTERVAL, EXPERIENCE_QUEUE, ExperienceRequest,
    ExperienceRuntime, ExperienceShared, LAYER_EXPERIENCE_HEURISTICS, ResetOutcome, current_day,
};

enum LoadOutcome {
    Missing,
    Loaded {
        meta: Box<ExpCheckpointMeta>,
        store: HeuristicStore,
        bytes: u64,
        recovered_corrupt: bool,
    },
    Failed(DegradeCode),
}

enum DiskLoad {
    Missing,
    Loaded {
        meta: Box<ExpCheckpointMeta>,
        store: HeuristicStore,
        bytes: u64,
        recovered_corrupt: bool,
    },
}

/// Supervise the worker under one task owner: a panic is isolated, the layer degrades to its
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

/// The worker loop itself. On cancellation it attempts one bounded final save when dirty.
async fn run_worker(
    shared: Arc<ExperienceShared>,
    mut rx: mpsc::Receiver<ExperienceRequest>,
    token: CancellationToken,
) {
    let runtime = ExperienceRuntime::from_shared(Arc::clone(&shared));
    let mut store = initial_store(&shared, &runtime);
    let mut generation = initial_generation();
    let first_start = matches!(
        runtime.layer_state(LAYER_EXPERIENCE_HEURISTICS),
        Some(LayerState::Starting)
    );
    let mut seen_dropped = ring_dropped(&shared);
    let mut persist_ok = *lock_persist(&shared);
    let mut dirty = false;
    let mut rx_open = true;

    if shared.heuristics {
        if first_start {
            match load_checkpoint(&shared).await {
                LoadOutcome::Missing => {
                    generation = 1;
                    runtime.transition(
                        LAYER_EXPERIENCE_HEURISTICS,
                        LayerEvent::InitReady { generation },
                    );
                }
                LoadOutcome::Loaded {
                    meta,
                    store: loaded,
                    bytes,
                    recovered_corrupt,
                } => {
                    if meta.scope == shared.scope {
                        store = loaded;
                        generation = 1;
                        shared
                            .counters
                            .checkpoint_loads
                            .fetch_add(1, Ordering::Relaxed);
                        shared
                            .counters
                            .checkpoint_bytes
                            .fetch_add(bytes, Ordering::Relaxed);
                        if recovered_corrupt {
                            shared
                                .counters
                                .checkpoint_failures
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        publish(&shared, &store);
                        runtime.transition(
                            LAYER_EXPERIENCE_HEURISTICS,
                            LayerEvent::InitReady { generation },
                        );
                    } else {
                        shared
                            .counters
                            .checkpoint_failures
                            .fetch_add(1, Ordering::Relaxed);
                        persist_ok = false;
                        set_persist(&shared, false);
                        runtime.transition(
                            LAYER_EXPERIENCE_HEURISTICS,
                            LayerEvent::InitFailed {
                                reason: DegradeCode::CheckpointCorrupt,
                            },
                        );
                    }
                }
                LoadOutcome::Failed(reason) => {
                    shared
                        .counters
                        .checkpoint_failures
                        .fetch_add(1, Ordering::Relaxed);
                    persist_ok = false;
                    set_persist(&shared, false);
                    runtime.transition(
                        LAYER_EXPERIENCE_HEURISTICS,
                        LayerEvent::InitFailed { reason },
                    );
                }
            }
        } else if let Some(LayerState::Degraded {
            serving: Some(old), ..
        }) = runtime.layer_state(LAYER_EXPERIENCE_HEURISTICS)
        {
            generation = old.saturating_add(1);
            runtime.transition(
                LAYER_EXPERIENCE_HEURISTICS,
                LayerEvent::RecoverReady { generation },
            );
        }
    }

    let mut last_save = Instant::now();
    loop {
        if token.is_cancelled() {
            break;
        }
        let pending_reset = shared
            .pending_reset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(all) = pending_reset {
            do_reset(
                &shared,
                &runtime,
                &mut store,
                &mut seen_dropped,
                &mut generation,
                &mut persist_ok,
                all,
            )
            .await;
            dirty = false;
            last_save = Instant::now();
            continue;
        }
        let deadline = tokio::time::Instant::from_std(last_save + CHECKPOINT_SAVE_INTERVAL);
        let req = tokio::select! {
            biased;
            () = token.cancelled() => break,
            req = rx.recv(), if rx_open => req,
            () = shared.notify.notified() => None,
            () = tokio::time::sleep_until(deadline) => None,
        };
        if drain_events(&shared, &runtime, &mut store, &mut seen_dropped) {
            dirty = true;
        }
        if let Some(req) = req {
            if rx.is_closed() {
                rx_open = false;
            }
            match req {
                ExperienceRequest::Reset { all } => {
                    do_reset(
                        &shared,
                        &runtime,
                        &mut store,
                        &mut seen_dropped,
                        &mut generation,
                        &mut persist_ok,
                        all,
                    )
                    .await;
                    dirty = false;
                    last_save = Instant::now();
                }
                ExperienceRequest::Save => {
                    if dirty && persist_ok && save_checkpoint(&shared, &store).await {
                        dirty = false;
                        last_save = Instant::now();
                    } else if dirty {
                        last_save = Instant::now();
                    }
                }
                ExperienceRequest::Barrier(ack) => {
                    // A reset requested via the shared pending slot must complete before the
                    // barrier acknowledges, so callers observe the deletion outcome.
                    let pending = shared
                        .pending_reset
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    if let Some(all) = pending {
                        do_reset(
                            &shared,
                            &runtime,
                            &mut store,
                            &mut seen_dropped,
                            &mut generation,
                            &mut persist_ok,
                            all,
                        )
                        .await;
                        dirty = false;
                        last_save = Instant::now();
                    }
                    let _ = ack.send(());
                }
            }
        }
        if rx_open && rx.is_closed() {
            rx_open = false;
        }
        if Instant::now().saturating_duration_since(last_save) >= CHECKPOINT_SAVE_INTERVAL {
            if dirty && persist_ok && save_checkpoint(&shared, &store).await {
                dirty = false;
            }
            last_save = Instant::now();
        }
    }
    if dirty && persist_ok && shared.heuristics {
        let _ = save_checkpoint(&shared, &store).await;
    }
}

fn initial_store(shared: &ExperienceShared, runtime: &ExperienceRuntime) -> HeuristicStore {
    if shared.heuristics
        && let Some(snapshot) = runtime.store_snapshot()
    {
        return (*snapshot).clone();
    }
    HeuristicStore::new(shared.scope, current_day())
}

fn initial_generation() -> u64 {
    0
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

fn per_checkpoint_path(dir: &std::path::Path, scope: gorca_layer::HashedScopeKey) -> PathBuf {
    dir.join(format!("{}.exp", scope.file_component()))
}

fn read_one_checkpoint(
    path: &std::path::Path,
) -> Result<Option<(ExpCheckpointMeta, HeuristicStore, u64)>, ExpError> {
    let bytes = match read_checkpoint_file(path) {
        Ok(b) => b,
        Err(ExpError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = u64::try_from(bytes.len()).unwrap_or(0);
    let (meta, store) = decode_exp_v1(&bytes)?;
    Ok(Some((meta, store, len)))
}

async fn load_checkpoint(shared: &ExperienceShared) -> LoadOutcome {
    let Some(dir) = shared.state_dir.clone() else {
        return LoadOutcome::Missing;
    };
    let path = per_checkpoint_path(&dir, shared.scope);
    let backup = path.with_extension("exp.1");
    let join = tokio::task::spawn_blocking(move || -> Result<DiskLoad, ExpError> {
        match read_one_checkpoint(&path) {
            Ok(Some((meta, store, bytes))) => Ok(DiskLoad::Loaded {
                meta: Box::new(meta),
                store,
                bytes,
                recovered_corrupt: false,
            }),
            Ok(None) => match read_one_checkpoint(&backup) {
                Ok(Some((meta, store, bytes))) => Ok(DiskLoad::Loaded {
                    meta: Box::new(meta),
                    store,
                    bytes,
                    recovered_corrupt: false,
                }),
                Ok(None) => Ok(DiskLoad::Missing),
                Err(e) => Err(e),
            },
            Err(primary_err) => match read_one_checkpoint(&backup) {
                Ok(Some((meta, store, bytes))) => {
                    // Drop the corrupt latest file so the next save does not rotate it over
                    // the good backup generation.
                    let _ = std::fs::remove_file(&path);
                    Ok(DiskLoad::Loaded {
                        meta: Box::new(meta),
                        store,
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
            bytes,
            recovered_corrupt,
        }))) => LoadOutcome::Loaded {
            meta,
            store,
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

fn drain_events(
    shared: &ExperienceShared,
    runtime: &ExperienceRuntime,
    store: &mut HeuristicStore,
    seen_dropped: &mut u64,
) -> bool {
    let Some(ring) = &shared.ring else {
        return false;
    };
    #[cfg(test)]
    assert_ne!(
        shared.worker_fault.swap(0, Ordering::Relaxed),
        1,
        "injected experience worker fault"
    );
    let (events, dropped_now) = {
        let mut ring = ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let events = ring.take_all();
        (events, ring.dropped_total())
    };
    let delta = dropped_now.saturating_sub(*seen_dropped);
    *seen_dropped = dropped_now;
    if delta > 0 {
        store.add_dropped(delta);
    }
    if events.is_empty() {
        return false;
    }
    let mut applied = false;
    for event in events {
        match store.apply_event(&event) {
            Ok(()) => {
                applied = true;
                if shared.heuristics {
                    shared
                        .counters
                        .heuristic_updates
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(_) => {
                shared
                    .counters
                    .events_dropped
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if applied {
        publish(shared, store);
        // Touch runtime so the layer stays observable as ready.
        let _ = runtime.layer_state(LAYER_EXPERIENCE_HEURISTICS);
    }
    applied
}

async fn save_checkpoint(shared: &ExperienceShared, store: &HeuristicStore) -> bool {
    let Some(dir) = shared.state_dir.clone() else {
        return false;
    };
    let store = store.clone();
    let scope = shared.scope;
    let join = tokio::task::spawn_blocking(move || -> Result<u64, ExpError> {
        let bytes = encode_exp_v1(&store)?;
        let len = u64::try_from(bytes.len()).unwrap_or(0);
        write_checkpoint_file(&dir, scope, &bytes)?;
        Ok(len)
    });
    if let Ok(Ok(Ok(len))) = tokio::time::timeout(CHECKPOINT_IO_DEADLINE, join).await {
        shared
            .counters
            .checkpoint_saves
            .fetch_add(1, Ordering::Relaxed);
        shared
            .counters
            .checkpoint_bytes
            .fetch_add(len, Ordering::Relaxed);
        true
    } else {
        shared
            .counters
            .checkpoint_failures
            .fetch_add(1, Ordering::Relaxed);
        false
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

#[allow(clippy::too_many_arguments)]
async fn do_reset(
    shared: &ExperienceShared,
    runtime: &ExperienceRuntime,
    store: &mut HeuristicStore,
    seen_dropped: &mut u64,
    generation: &mut u64,
    persist_ok: &mut bool,
    all: bool,
) {
    store.reset(current_day());
    *seen_dropped = ring_dropped(shared);
    publish(shared, store);
    let has_dir = shared.state_dir.is_some();
    let outcome = if let Some(dir) = shared.state_dir.clone() {
        let scope = shared.scope;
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
        shared
            .counters
            .checkpoint_failures
            .fetch_add(1, Ordering::Relaxed);
    }
    *persist_ok = deleted;
    set_persist(shared, deleted);
    if shared.heuristics {
        runtime.transition(LAYER_EXPERIENCE_HEURISTICS, LayerEvent::Reset);
        runtime.transition(LAYER_EXPERIENCE_HEURISTICS, LayerEvent::Enable);
        if deleted {
            *generation = generation.saturating_add(1).max(1);
            runtime.transition(
                LAYER_EXPERIENCE_HEURISTICS,
                LayerEvent::InitReady {
                    generation: *generation,
                },
            );
            // A previous checkpoint failure left the layer degraded; reset restores serving.
            if shared.policy.lock().is_ok_and(|p| p.is_some()) {
                publish(shared, store);
            }
        } else {
            runtime.transition(
                LAYER_EXPERIENCE_HEURISTICS,
                LayerEvent::InitFailed {
                    reason: DegradeCode::Unavailable,
                },
            );
        }
    }
    if has_dir {
        notify_reset(shared, all, outcome);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_layer::{
        ChannelCode, DwellBucket, ExpEvent, HashedScopeKey, ModeCode, NodeClass, OutcomeCode,
    };
    use std::os::unix::fs::PermissionsExt as _;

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
}
