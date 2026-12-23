// SPDX-License-Identifier: GPL-3.0-or-later
//! Single supervised content-map worker (ADR-0039 §5.3): extracts fused vectors from the
//! already-built content `node_views`, builds the deterministic SOM on a blocking thread under
//! a deadline and cancellation flag, and publishes immutable RAM snapshots.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gorca_content::{COMMON_DIM, FuseParams, fuse};
use gorca_graph::GraphScope;
use gorca_layer::DegradeCode;
use gorca_map::{
    ArithmeticProfile, BuildOutcome, MapError, MapFallback, MapParams, SomMap, UpdateParams,
    UpdateStats, Vectors, anchored_update_without_old_vectors,
};
use gorca_rt::{CancellationToken, mpsc};

use super::runtime::{
    MAP_REQUEST_QUEUE, MapLookup, MapRequest, MapRequestKind, MapRuntime, MapSnapshot,
};
use crate::representation::{RelatedIndex, ScopeNodeRef};

/// Supervise the map worker under one task owner: panics are isolated, the layer degrades and
/// the worker restarts with bounded backoff until cancellation.
pub async fn run_worker_supervised(
    runtime: MapRuntime,
    rx: mpsc::Receiver<MapRequest>,
    token: CancellationToken,
) {
    let mut rx = rx;
    loop {
        if token.is_cancelled() {
            return;
        }
        let child_token = token.child_token();
        let child_runtime = runtime.clone();
        let mut child = tokio::spawn(async move {
            run_worker(child_runtime, rx, child_token).await;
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
        if runtime.experience().map_surface_enabled() {
            runtime.abort_inflight(DegradeCode::Unavailable);
        }
        tracing::error!(panicked = outcome.is_err(), "map worker fault; restarting");
        let (tx, new_rx) = mpsc::channel(MAP_REQUEST_QUEUE);
        runtime.install_sender(Some(tx));
        rx = new_rx;
        tokio::select! {
            () = token.cancelled() => return,
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

fn pending_wake_time(pending: &[MapRequest]) -> Option<Instant> {
    pending
        .iter()
        .map(|r| match r.debounce_until {
            Some(t) => t.min(r.deadline),
            None => r.deadline,
        })
        .min()
}

async fn run_worker(
    runtime: MapRuntime,
    mut rx: mpsc::Receiver<MapRequest>,
    token: CancellationToken,
) {
    let mut pending: Vec<MapRequest> = Vec::new();
    loop {
        let wake_time = pending_wake_time(&pending);
        let wake = async move {
            if let Some(t) = wake_time {
                tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = token.cancelled() => return,
            request = rx.recv() => {
                let Some(request) = request else {
                    return;
                };
                if request.kind == MapRequestKind::Update && request.debounce_until.is_some() {
                    if request.cancel.load(Ordering::Relaxed) {
                        continue;
                    }
                    if let Some(slot) = pending
                        .iter_mut()
                        .find(|r| r.key.scope == request.key.scope)
                    {
                        slot.cancel.store(true, Ordering::Relaxed);
                        *slot = request;
                    } else {
                        pending.push(request);
                    }
                } else {
                    pending.retain(|r| {
                        if r.key.scope == request.key.scope {
                            r.cancel.store(true, Ordering::Relaxed);
                            false
                        } else {
                            true
                        }
                    });
                    handle_request(&runtime, request).await;
                }
            }
            () = wake => {
                let now = Instant::now();
                let mut due = Vec::new();
                let mut index = 0usize;
                while index < pending.len() {
                    let ready = match pending[index].debounce_until {
                        Some(t) => t.min(pending[index].deadline) <= now,
                        None => pending[index].deadline <= now,
                    };
                    if ready {
                        due.push(pending.remove(index));
                    } else {
                        index += 1;
                    }
                }
                for request in due {
                    if request.cancel.load(Ordering::Relaxed) {
                        continue;
                    }
                    handle_request(&runtime, request).await;
                }
            }
        }
    }
}

async fn handle_request(runtime: &MapRuntime, request: MapRequest) {
    #[cfg(test)]
    if runtime.take_worker_fault() {
        assert_eq!(1, 0, "injected map worker fault");
    }
    if request.cancel.load(Ordering::Relaxed) {
        return;
    }
    let now = Instant::now();
    if now >= request.deadline {
        runtime.complete_failure(request.job, request.key, DegradeCode::Timeout);
        return;
    }
    let remaining = request.deadline.saturating_duration_since(now);
    let job = request.job;
    let key = request.key;
    let kind = request.kind;
    let previous = if kind == MapRequestKind::Update {
        match runtime.lookup(&key) {
            MapLookup::Ready(snapshot) => Some(snapshot),
            MapLookup::Pending
            | MapLookup::Fallback(_)
            | MapLookup::Failed
            | MapLookup::Missing
            | MapLookup::Disabled => None,
        }
    } else {
        None
    };
    let wait_cancel = Arc::clone(&request.cancel);
    let index = Arc::clone(&request.index);
    let join = tokio::task::spawn_blocking(move || {
        build_from_index(&index, kind, previous.as_deref(), &wait_cancel)
    });
    let deadline = tokio::time::Instant::from_std(now + remaining);
    let joined = tokio::time::timeout_at(deadline, join).await;
    match joined {
        Ok(Ok(Ok((outcome, targets, update_stats)))) => match outcome {
            BuildOutcome::Ready(map) => {
                if request.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let generation = runtime.next_generation();
                let snapshot = Arc::new(MapSnapshot {
                    key,
                    generation,
                    map: Arc::new(*map),
                    targets: Arc::from(targets),
                    update_stats,
                });
                runtime.complete_ready(job, key, snapshot, kind);
            }
            BuildOutcome::Fallback(reason) => {
                if request.cancel.load(Ordering::Relaxed) {
                    return;
                }
                runtime.complete_fallback(job, key, reason, kind);
            }
        },
        Ok(Ok(Err(MapError::Cancelled))) => {
            if !request.cancel.load(Ordering::Relaxed) {
                runtime.complete_failure(job, key, DegradeCode::Unavailable);
            }
        }
        Ok(Ok(Err(error))) => {
            tracing::debug!(error = %error, "map build failed");
            runtime.complete_failure(job, key, DegradeCode::Unavailable);
        }
        Ok(Err(_)) => {
            tracing::warn!("map build job fault");
            runtime.complete_failure(job, key, DegradeCode::Unavailable);
        }
        Err(_) => {
            request.cancel.store(true, Ordering::Relaxed);
            runtime.complete_failure(job, key, DegradeCode::Timeout);
        }
    }
}

/// Extract fused unit content vectors from the already-built content index, then build or
/// anchored-update the SOM. Updates match targets by identity for hysteresis/correspondence and
/// preserve the previous generation until the new one is ready.
fn build_from_index(
    index: &RelatedIndex,
    kind: MapRequestKind,
    previous: Option<&MapSnapshot>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(BuildOutcome, Vec<ScopeNodeRef>, Option<UpdateStats>), MapError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(MapError::Cancelled);
    }
    if !index.is_content() {
        return Err(MapError::IncompatibleUpdate);
    }
    let views = index.content_views();
    let targets = &index.targets;
    if views.len() != targets.len() {
        return Err(MapError::IncompatibleUpdate);
    }
    let fuse_params = FuseParams::v1();
    let mut data: Vec<f32> = Vec::with_capacity(views.len().saturating_mul(COMMON_DIM));
    let mut kept: Vec<ScopeNodeRef> = Vec::with_capacity(views.len());
    for (i, (view, target)) in views.iter().zip(targets.iter()).enumerate() {
        if i % 64 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(MapError::Cancelled);
        }
        let Some(view) = view else {
            continue;
        };
        let Some(fused) = fuse(view, &fuse_params) else {
            continue;
        };
        if fused.len() != COMMON_DIM {
            return Err(MapError::IncompatibleUpdate);
        }
        data.extend_from_slice(&fused);
        kept.push(*target);
    }
    let vectors = Vectors::from_flat(COMMON_DIM, data)?;
    let params = MapParams::v1();
    if kind == MapRequestKind::Update
        && let Some(previous) = previous
    {
        if vectors.len() < params.min_items {
            return Ok((
                BuildOutcome::Fallback(MapFallback::SmallData {
                    items: vectors.len(),
                    minimum: params.min_items,
                }),
                kept,
                None,
            ));
        }
        if previous.targets.len() != previous.map.item_count() {
            return Err(MapError::IncompatibleUpdate);
        }
        let mut old_index: HashMap<(GraphScope, crate::review::cursor::ReviewNode), u32> =
            HashMap::with_capacity(previous.targets.len());
        for (i, target) in previous.targets.iter().enumerate() {
            old_index.insert(
                (target.scope, target.node),
                u32::try_from(i).unwrap_or(u32::MAX),
            );
        }
        let correspondence: Vec<Option<u32>> = kept
            .iter()
            .map(|target| old_index.get(&(target.scope, target.node)).copied())
            .collect();
        let update_params = UpdateParams::v1(vectors.len(), previous.map.cell_count());
        match anchored_update_without_old_vectors(
            previous.map.as_ref(),
            &vectors,
            Some(&correspondence),
            &params,
            update_params,
            ArithmeticProfile::Runtime,
            Some(cancel),
        ) {
            Ok(outcome) => {
                return Ok((
                    BuildOutcome::Ready(Box::new(outcome.map)),
                    kept,
                    Some(outcome.stats),
                ));
            }
            Err(MapError::InsufficientCells { filled, minimum }) => {
                return Ok((
                    BuildOutcome::Fallback(MapFallback::TooFewCells { filled, minimum }),
                    kept,
                    None,
                ));
            }
            Err(error) => return Err(error),
        }
    }
    let outcome = SomMap::build(&vectors, &params, ArithmeticProfile::Runtime, Some(cancel))?;
    Ok((outcome, kept, None))
}
