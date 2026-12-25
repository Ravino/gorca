// SPDX-License-Identifier: GPL-3.0-or-later
//! Single representation worker (ADR-0036 §5.2): builds one field at a time off the Reader,
//! under a deadline and cooperative cancellation, and sends replies back as background messages.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gorca_graph::{GraphKeys, GraphLimits, GraphScope, GraphSnapshot};
use gorca_represent::build_field_with_cancel;
use gorca_represent::tables::FieldParams;
use gorca_rt::CancellationToken;
use gorca_rt::mpsc;

use super::related::{
    build_content_index_with_learned, build_related_index_with_budget, rank_index,
    rank_index_cancelled,
};
use super::semantic_alt::compute_semantic_alt;
use super::{
    FieldKey, READER_DEADLINE_GRACE, REPR_REQUEST_QUEUE, ReprError, ReprReply, ReprRequest,
    ReprRequestKind, RepresentationRuntime, ScopeField, ScopeNodeRef, ScopeSource,
};
use crate::reader::BackgroundMsg;
use crate::review::cursor::ReviewNode;
use crate::review::graph::desktop_snapshot_from_parts;

/// Build one scope from its live source on the calling (blocking) thread. Pure CPU; checks
/// cancellation before, between and (through the field build) inside the phases.
pub(crate) fn build_graph_from_source(
    source: &ScopeSource,
    key: &FieldKey,
    params: &FieldParams,
    keys: GraphKeys,
    cancel: &AtomicBool,
) -> Result<(GraphSnapshot, Vec<ScopeNodeRef>), ReprError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ReprError::Canceled);
    }
    let limits = GraphLimits {
        max_nodes: params.max_nodes,
        include_geometry: params.include_geometry,
    };
    let (graph, targets): (GraphSnapshot, Vec<ScopeNodeRef>) = match source {
        ScopeSource::Fixture(snapshot, refs) => {
            if refs.len() != snapshot.nodes.len() {
                return Err(ReprError::Internal);
            }
            (snapshot.clone(), refs.clone())
        }
        ScopeSource::Surface(surface, handle) => {
            let (graph, ids) = handle.graph_snapshot_with_ids(
                *surface,
                limits,
                keys,
                handle.graph_meta(),
                key.epoch,
            );
            if cancel.load(Ordering::Relaxed) {
                return Err(ReprError::Canceled);
            }
            let scope = GraphScope::Surface(*surface);
            let targets = ids
                .iter()
                .map(|&node| ScopeNodeRef {
                    scope,
                    node: ReviewNode::Node(node),
                })
                .collect();
            (graph, targets)
        }
        ScopeSource::Document(doc, read, meta) => {
            let (graph, ids) =
                read.with(|d| d.graph_snapshot_for_with_ids(*doc, *meta, limits, keys, key.epoch));
            if cancel.load(Ordering::Relaxed) {
                return Err(ReprError::Canceled);
            }
            let scope = GraphScope::Document(*doc);
            let targets = ids
                .iter()
                .map(|&node| ScopeNodeRef {
                    scope,
                    node: ReviewNode::Doc { doc: *doc, node },
                })
                .collect();
            (graph, targets)
        }
        ScopeSource::Desktop(parts) => {
            let (graph, refs) = desktop_snapshot_from_parts(parts, limits, keys, key.epoch);
            if cancel.load(Ordering::Relaxed) {
                return Err(ReprError::Canceled);
            }
            let targets = refs
                .into_iter()
                .map(|(surface, node)| ScopeNodeRef {
                    scope: GraphScope::Surface(surface),
                    node,
                })
                .collect();
            (graph, targets)
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(ReprError::Canceled);
    }
    if graph.scope != key.scope {
        return Err(ReprError::Internal);
    }
    // The live source revision may advance between enqueue and snapshot capture (mirror writes
    // bump it on every apply). Scope and privacy epoch are the compatibility checks; the built
    // field is stamped with the snapshot revision actually used.
    if graph.epoch != key.epoch {
        return Err(ReprError::Stale);
    }
    if targets.len() != graph.nodes.len() {
        return Err(ReprError::Internal);
    }
    Ok((graph, targets))
}

pub(crate) fn build_from_source(
    source: &ScopeSource,
    key: &FieldKey,
    params: &FieldParams,
    keys: GraphKeys,
    cancel: &AtomicBool,
) -> Result<ScopeField, ReprError> {
    let (graph, targets) = build_graph_from_source(source, key, params, keys, cancel)?;
    let availability = [
        gorca_represent::units::Milli::from_per_mille(key.availability[0]),
        gorca_represent::units::Milli::from_per_mille(key.availability[1]),
        gorca_represent::units::Milli::from_per_mille(key.availability[2]),
    ];
    let context = [
        gorca_represent::units::Milli::from_per_mille(key.context[0]),
        gorca_represent::units::Milli::from_per_mille(key.context[1]),
        gorca_represent::units::Milli::from_per_mille(key.context[2]),
    ];
    let check = || cancel.load(Ordering::Relaxed);
    let Some(field) = build_field_with_cancel(&graph, availability, context, params, &check) else {
        return Err(ReprError::Canceled);
    };
    if field.scope() != key.scope {
        return Err(ReprError::Internal);
    }
    let rev = field.revision();
    let epoch = field.epoch();
    let mut built_key = *key;
    built_key.revision = rev;
    Ok(ScopeField {
        key: built_key,
        snapshot: Arc::new(field),
        targets: targets.into(),
        rev,
        epoch,
    })
}

/// Reply metadata kept by the supervisor so a panicked, aborted or timed-out inner worker task
/// still produces the typed timeout/internal failure for its cache entry.
#[derive(Clone)]
enum ReplyKind {
    Field,
    RelatedBuild,
    RelatedQuery { current: u32 },
    SemanticAlt { node: u32 },
}

#[derive(Clone)]
struct ReplyMeta {
    job: u64,
    key: FieldKey,
    kind: ReplyKind,
}

impl ReplyMeta {
    fn from_request(req: &ReprRequest) -> Self {
        let kind = match req.kind {
            ReprRequestKind::Field => ReplyKind::Field,
            ReprRequestKind::RelatedBuild { .. } => ReplyKind::RelatedBuild,
            ReprRequestKind::RelatedQuery { current, .. } => ReplyKind::RelatedQuery { current },
            ReprRequestKind::SemanticAlternative { field_node, .. } => {
                ReplyKind::SemanticAlt { node: field_node }
            }
        };
        Self {
            job: req.job,
            key: req.key,
            kind,
        }
    }

    fn failure(&self, err: ReprError) -> ReprReply {
        match self.kind {
            ReplyKind::Field => ReprReply::Failed {
                job: self.job,
                key: self.key,
                err,
            },
            ReplyKind::RelatedBuild => ReprReply::RelatedBuildFailed {
                job: self.job,
                key: self.key,
                err,
            },
            ReplyKind::RelatedQuery { current } => ReprReply::RelatedQueryFailed {
                job: self.job,
                key: self.key,
                node: current,
                err,
            },
            ReplyKind::SemanticAlt { node } => ReprReply::SemanticAltFailed {
                job: self.job,
                key: self.key,
                node,
                err,
            },
        }
    }
}

fn failure_reply(job: u64, key: FieldKey, kind: &ReprRequestKind, err: ReprError) -> ReprReply {
    match kind {
        ReprRequestKind::Field => ReprReply::Failed { job, key, err },
        ReprRequestKind::RelatedBuild { .. } => ReprReply::RelatedBuildFailed { job, key, err },
        ReprRequestKind::RelatedQuery { current, .. } => ReprReply::RelatedQueryFailed {
            job,
            key,
            node: *current,
            err,
        },
        ReprRequestKind::SemanticAlternative { field_node, .. } => ReprReply::SemanticAltFailed {
            job,
            key,
            node: *field_node,
            err,
        },
    }
}

/// Run one job with its absolute deadline, `catch_unwind` at the boundary and cooperative
/// cancellation. The blocking task is detached on timeout but stops at the next cancel check.
pub async fn run_worker_job(request: ReprRequest, runtime: &RepresentationRuntime) -> ReprReply {
    run_worker_job_with_cancel(request, runtime, Arc::new(AtomicBool::new(false))).await
}

/// Run one job with an externally owned cancellation flag shared with the supervisor and
/// runtime revocations; this flag reaches the detached blocking closure even when the future
/// is aborted before its timeout arm is polled.
async fn run_worker_job_with_cancel(
    request: ReprRequest,
    runtime: &RepresentationRuntime,
    cancel: Arc<AtomicBool>,
) -> ReprReply {
    let reply = run_worker_job_inner_with_cancel(request, runtime, cancel).await;
    runtime.drop_in_flight();
    reply
}

#[cfg(test)]
pub(crate) async fn run_worker_job_inner(
    request: ReprRequest,
    runtime: &RepresentationRuntime,
) -> ReprReply {
    run_worker_job_inner_with_cancel(request, runtime, Arc::new(AtomicBool::new(false))).await
}

async fn run_worker_job_inner_with_cancel(
    request: ReprRequest,
    runtime: &RepresentationRuntime,
    cancel: Arc<AtomicBool>,
) -> ReprReply {
    let ReprRequest {
        job,
        key,
        source,
        kind,
        deadline,
    } = request;
    if deadline <= Instant::now() {
        return failure_reply(job, key, &kind, ReprError::Timeout);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    match kind {
        ReprRequestKind::Field => {
            let params = *runtime.params();
            let keys = runtime.keys();
            let cancel_task = Arc::clone(&cancel);
            let started = Instant::now();
            let task = tokio::task::spawn_blocking(move || {
                let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    build_from_source(&source, &key, &params, keys, &cancel_task)
                }));
                match res {
                    Ok(Ok(field)) => Ok(field),
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(ReprError::Internal),
                }
            });
            match tokio::time::timeout(remaining, task).await {
                Ok(Ok(Ok(field))) => {
                    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    runtime.note_build_ms(ms);
                    ReprReply::Built {
                        job,
                        key,
                        field: Arc::new(field),
                    }
                }
                Ok(Ok(Err(err))) => ReprReply::Failed { job, key, err },
                Ok(Err(_)) => ReprReply::Failed {
                    job,
                    key,
                    err: ReprError::Internal,
                },
                Err(_) => {
                    cancel.store(true, Ordering::Relaxed);
                    ReprReply::Failed {
                        job,
                        key,
                        err: ReprError::Timeout,
                    }
                }
            }
        }
        ReprRequestKind::RelatedBuild {
            current,
            budget_bytes,
        } => {
            let Some(session) = runtime.session_key() else {
                return ReprReply::RelatedBuildFailed {
                    job,
                    key,
                    err: ReprError::Unavailable,
                };
            };
            let params = *runtime.params();
            let keys = runtime.keys();
            let cancel_task = Arc::clone(&cancel);
            let rt = runtime.clone();
            let content = rt.content_active();
            let learned = rt.learned_operators();
            let task = tokio::task::spawn_blocking(move || {
                let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    if content {
                        build_content_index_with_learned(
                            &source,
                            &key,
                            &params,
                            keys,
                            &session,
                            &cancel_task,
                            rt.counters(),
                            current,
                            rt.related_store_budget(),
                            learned,
                            budget_bytes,
                            Some(deadline),
                        )
                    } else {
                        build_related_index_with_budget(
                            &source,
                            &key,
                            &params,
                            keys,
                            &session,
                            &cancel_task,
                            rt.counters(),
                            current,
                            rt.related_store_budget(),
                        )
                    }
                }));
                match res {
                    Ok(Ok((index, query))) => Ok((index, query)),
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(ReprError::Internal),
                }
            });
            match tokio::time::timeout(remaining, task).await {
                Ok(Ok(Ok((index, query)))) => ReprReply::RelatedBuilt {
                    job,
                    key,
                    index: Arc::new(index),
                    query,
                },
                Ok(Ok(Err(err))) => ReprReply::RelatedBuildFailed { job, key, err },
                Ok(Err(_)) => ReprReply::RelatedBuildFailed {
                    job,
                    key,
                    err: ReprError::Internal,
                },
                Err(_) => {
                    cancel.store(true, Ordering::Relaxed);
                    ReprReply::RelatedBuildFailed {
                        job,
                        key,
                        err: ReprError::Timeout,
                    }
                }
            }
        }
        ReprRequestKind::RelatedQuery { index, current } => {
            let cancel_task = Arc::clone(&cancel);
            let task = tokio::task::spawn_blocking(move || {
                std::panic::catch_unwind(AssertUnwindSafe(|| {
                    rank_index_cancelled(&index, current, &cancel_task)
                }))
            });
            let timeout = tokio::time::timeout(remaining, task).await;
            let expired = Instant::now() >= deadline;
            if timeout.is_err() || expired {
                cancel.store(true, Ordering::Relaxed);
                return ReprReply::RelatedQueryFailed {
                    job,
                    key,
                    node: current,
                    err: ReprError::Timeout,
                };
            }
            match timeout {
                Ok(Ok(Ok(Ok(ranking)))) => ReprReply::RelatedQueried {
                    job,
                    key,
                    node: current,
                    ranking,
                },
                Ok(Ok(Ok(Err(ReprError::Canceled)))) | Err(_) => ReprReply::RelatedQueryFailed {
                    job,
                    key,
                    node: current,
                    err: ReprError::Timeout,
                },
                Ok(Ok(Ok(Err(err)))) => ReprReply::RelatedQueryFailed {
                    job,
                    key,
                    node: current,
                    err,
                },
                Ok(Ok(Err(_)) | Err(_)) => ReprReply::RelatedQueryFailed {
                    job,
                    key,
                    node: current,
                    err: ReprError::Internal,
                },
            }
        }
        ReprRequestKind::SemanticAlternative {
            field,
            index,
            field_node,
            related_node,
        } => {
            let cancel_task = Arc::clone(&cancel);
            let task = tokio::task::spawn_blocking(move || {
                let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    compute_semantic_alt(
                        &field,
                        index.as_deref(),
                        field_node,
                        related_node,
                        &cancel_task,
                    )
                }));
                match res {
                    Ok(Ok(alt)) => Ok(alt),
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(ReprError::Internal),
                }
            });
            let timeout = tokio::time::timeout(remaining, task).await;
            let expired = Instant::now() >= deadline;
            if timeout.is_err() || expired {
                cancel.store(true, Ordering::Relaxed);
                return ReprReply::SemanticAltFailed {
                    job,
                    key,
                    node: field_node,
                    err: ReprError::Timeout,
                };
            }
            match timeout {
                Ok(Ok(Ok(alt))) => ReprReply::SemanticAltDone {
                    job,
                    key,
                    node: field_node,
                    alt,
                },
                Ok(Ok(Err(ReprError::Canceled))) | Err(_) => ReprReply::SemanticAltFailed {
                    job,
                    key,
                    node: field_node,
                    err: ReprError::Timeout,
                },
                Ok(Ok(Err(err))) => ReprReply::SemanticAltFailed {
                    job,
                    key,
                    node: field_node,
                    err,
                },
                Ok(Err(_)) => ReprReply::SemanticAltFailed {
                    job,
                    key,
                    node: field_node,
                    err: ReprError::Internal,
                },
            }
        }
    }
}

/// Synchronous single-job path (tests and deterministic fixtures; no deadline).
pub fn run_single_job(request: ReprRequest, runtime: &RepresentationRuntime) -> ReprReply {
    let ReprRequest {
        job,
        key,
        source,
        kind,
        deadline,
    } = request;
    match kind {
        ReprRequestKind::Field => {
            let cancel = AtomicBool::new(false);
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                build_from_source(&source, &key, runtime.params(), runtime.keys(), &cancel)
            }));
            match res {
                Ok(Ok(field)) => ReprReply::Built {
                    job,
                    key,
                    field: Arc::new(field),
                },
                Ok(Err(err)) => ReprReply::Failed { job, key, err },
                Err(_) => ReprReply::Failed {
                    job,
                    key,
                    err: ReprError::Internal,
                },
            }
        }
        ReprRequestKind::RelatedBuild {
            current,
            budget_bytes,
        } => {
            let Some(session) = runtime.session_key() else {
                return ReprReply::RelatedBuildFailed {
                    job,
                    key,
                    err: ReprError::Unavailable,
                };
            };
            let cancel = AtomicBool::new(false);
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                if runtime.content_active() {
                    build_content_index_with_learned(
                        &source,
                        &key,
                        runtime.params(),
                        runtime.keys(),
                        &session,
                        &cancel,
                        runtime.counters(),
                        current,
                        runtime.related_store_budget(),
                        runtime.learned_operators(),
                        budget_bytes,
                        Some(deadline),
                    )
                } else {
                    build_related_index_with_budget(
                        &source,
                        &key,
                        runtime.params(),
                        runtime.keys(),
                        &session,
                        &cancel,
                        runtime.counters(),
                        current,
                        runtime.related_store_budget(),
                    )
                }
            }));
            match res {
                Ok(Ok((index, query))) => ReprReply::RelatedBuilt {
                    job,
                    key,
                    index: Arc::new(index),
                    query,
                },
                Ok(Err(err)) => ReprReply::RelatedBuildFailed { job, key, err },
                Err(_) => ReprReply::RelatedBuildFailed {
                    job,
                    key,
                    err: ReprError::Internal,
                },
            }
        }
        ReprRequestKind::RelatedQuery { index, current } => {
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| rank_index(&index, current)));
            match res {
                Ok(ranking) => ReprReply::RelatedQueried {
                    job,
                    key,
                    node: current,
                    ranking,
                },
                Err(_) => ReprReply::RelatedQueryFailed {
                    job,
                    key,
                    node: current,
                    err: ReprError::Internal,
                },
            }
        }
        ReprRequestKind::SemanticAlternative {
            field,
            index,
            field_node,
            related_node,
        } => {
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                compute_semantic_alt(
                    &field,
                    index.as_deref(),
                    field_node,
                    related_node,
                    &AtomicBool::new(false),
                )
            }));
            match res {
                Ok(Ok(alt)) => ReprReply::SemanticAltDone {
                    job,
                    key,
                    node: field_node,
                    alt,
                },
                Ok(Err(err)) => ReprReply::SemanticAltFailed {
                    job,
                    key,
                    node: field_node,
                    err,
                },
                Err(_) => ReprReply::SemanticAltFailed {
                    job,
                    key,
                    node: field_node,
                    err: ReprError::Internal,
                },
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
fn test_panic_fault() -> ! {
    panic!("test representation worker fault");
}

/// The supervised single worker task. Latest-wins per scope for field and related builds;
/// queries run in arrival order. Each job runs in its own inner task owned by this supervisor:
/// a panicked or aborted worker task produces a typed failure and the next job starts a fresh
/// worker (R-7/S-5). Deadlines are absolute from enqueue; expired queued requests fail without
/// starting, and a full background lane falls back to applying the reply to shared state so a
/// cache entry never wedges in `Building`.
pub async fn run_worker(
    mut rx: mpsc::Receiver<ReprRequest>,
    replies: mpsc::Sender<BackgroundMsg>,
    token: CancellationToken,
    runtime: RepresentationRuntime,
) {
    use tokio::task::JoinHandle;

    struct Running {
        progress: ReplyMeta,
        handle: JoinHandle<ReprReply>,
        deadline: Instant,
        abort_at: Instant,
        cancel: Arc<AtomicBool>,
    }

    enum Event {
        Cancel,
        Revoked,
        Request(Option<ReprRequest>),
        Joined(Result<ReprReply, tokio::task::JoinError>),
        Timer,
    }

    fn enqueue_slot(
        pending: &mut Vec<ReprRequest>,
        req: ReprRequest,
        runtime: &RepresentationRuntime,
    ) {
        if let Some(slot) = pending.iter_mut().find(|r| r.key.scope == req.key.scope) {
            *slot = req;
        } else {
            pending.push(req);
            runtime.bump_in_flight();
        }
    }

    fn enqueue(
        req: ReprRequest,
        fields: &mut Vec<ReprRequest>,
        related: &mut Vec<ReprRequest>,
        queries: &mut Vec<ReprRequest>,
        runtime: &RepresentationRuntime,
    ) {
        match req.kind {
            ReprRequestKind::Field => enqueue_slot(fields, req, runtime),
            ReprRequestKind::RelatedBuild { .. } => enqueue_slot(related, req, runtime),
            ReprRequestKind::RelatedQuery { .. } | ReprRequestKind::SemanticAlternative { .. } => {
                queries.push(req);
                runtime.bump_in_flight();
            }
        }
    }

    async fn deliver(
        reply: ReprReply,
        replies: &mpsc::Sender<BackgroundMsg>,
        runtime: &RepresentationRuntime,
    ) {
        let fallback = reply.clone();
        let msg = BackgroundMsg::Representation(Box::new(reply));
        if replies.try_send(msg).is_err() {
            let sent = tokio::time::timeout(
                Duration::from_millis(5),
                replies.send(BackgroundMsg::Representation(Box::new(fallback.clone()))),
            )
            .await;
            if !matches!(sent, Ok(Ok(()))) {
                // Never leave the shared cache in Building when the Reader lane is full/closed.
                let _ = runtime.complete(&fallback);
            }
        }
    }

    fn pending_len(
        fields: &[ReprRequest],
        related: &[ReprRequest],
        queries: &[ReprRequest],
    ) -> usize {
        fields.len() + related.len() + queries.len()
    }

    fn take_next(
        fields: &mut Vec<ReprRequest>,
        related: &mut Vec<ReprRequest>,
        queries: &mut Vec<ReprRequest>,
    ) -> Option<ReprRequest> {
        if !fields.is_empty() {
            return Some(fields.remove(0));
        }
        // A semantic-alternative job is independent of the Related index and carries a 250 ms
        // deadline; run it ahead of an 800 ms Related build so a pending build cannot starve it.
        if let Some(pos) = queries
            .iter()
            .position(|r| matches!(r.kind, ReprRequestKind::SemanticAlternative { .. }))
        {
            return Some(queries.remove(pos));
        }
        if !related.is_empty() {
            return Some(related.remove(0));
        }
        if !queries.is_empty() {
            return Some(queries.remove(0));
        }
        None
    }

    async fn expire_pending(
        pending: &mut Vec<ReprRequest>,
        runtime: &RepresentationRuntime,
        replies: &mpsc::Sender<BackgroundMsg>,
        now: Instant,
    ) {
        let mut i = 0usize;
        while i < pending.len() {
            if pending[i].deadline <= now {
                let req = pending.remove(i);
                let reply = failure_reply(req.job, req.key, &req.kind, ReprError::Timeout);
                runtime.drop_in_flight();
                deliver(reply, replies, runtime).await;
            } else {
                i += 1;
            }
        }
    }

    async fn expire_revoked(
        pending: &mut Vec<ReprRequest>,
        runtime: &RepresentationRuntime,
        replies: &mpsc::Sender<BackgroundMsg>,
    ) {
        let mut i = 0usize;
        while i < pending.len() {
            if runtime.request_is_revoked(&pending[i]) {
                let req = pending.remove(i);
                let reply = failure_reply(req.job, req.key, &req.kind, ReprError::Canceled);
                runtime.drop_in_flight();
                deliver(reply, replies, runtime).await;
            } else {
                i += 1;
            }
        }
    }

    let mut pending_fields: Vec<ReprRequest> = Vec::new();
    let mut pending_related: Vec<ReprRequest> = Vec::new();
    let mut pending_queries: Vec<ReprRequest> = Vec::new();
    let mut running: Option<Running> = None;
    let mut rx_open = true;

    loop {
        #[cfg(test)]
        assert!(
            !runtime.take_test_worker_fault_if(3),
            "test representation supervisor fault"
        );
        if token.is_cancelled() {
            if let Some(r) = running.take() {
                r.cancel.store(true, Ordering::Relaxed);
                runtime.finish_active_job(r.progress.job);
                r.handle.abort();
                let _ = r.handle.await;
                runtime.drop_in_flight();
                deliver(r.progress.failure(ReprError::Canceled), &replies, &runtime).await;
            }
            for list in [
                &mut pending_fields,
                &mut pending_related,
                &mut pending_queries,
            ] {
                for req in list.drain(..) {
                    let meta = ReplyMeta::from_request(&req);
                    runtime.drop_in_flight();
                    deliver(meta.failure(ReprError::Canceled), &replies, &runtime).await;
                }
            }
            break;
        }
        let now = Instant::now();
        expire_pending(&mut pending_fields, &runtime, &replies, now).await;
        expire_pending(&mut pending_related, &runtime, &replies, now).await;
        expire_pending(&mut pending_queries, &runtime, &replies, now).await;

        if running.as_ref().is_some_and(|r| r.abort_at <= now) {
            if let Some(r) = running.take() {
                r.cancel.store(true, Ordering::Relaxed);
                runtime.finish_active_job(r.progress.job);
                r.handle.abort();
                let _ = r.handle.await;
                runtime.drop_in_flight();
                deliver(r.progress.failure(ReprError::Timeout), &replies, &runtime).await;
            }
            continue;
        }

        if running.is_none() {
            let Some(req) = take_next(
                &mut pending_fields,
                &mut pending_related,
                &mut pending_queries,
            ) else {
                if !rx_open {
                    break;
                }
                let event = tokio::select! {
                    biased;
                    () = token.cancelled() => Event::Cancel,
                    () = runtime.revocation_notified() => Event::Revoked,
                    req = rx.recv() => Event::Request(req),
                };
                match event {
                    Event::Request(Some(req)) => {
                        enqueue(
                            req,
                            &mut pending_fields,
                            &mut pending_related,
                            &mut pending_queries,
                            &runtime,
                        );
                        while pending_len(&pending_fields, &pending_related, &pending_queries)
                            < REPR_REQUEST_QUEUE
                        {
                            let Ok(req) = rx.try_recv() else {
                                break;
                            };
                            enqueue(
                                req,
                                &mut pending_fields,
                                &mut pending_related,
                                &mut pending_queries,
                                &runtime,
                            );
                        }
                    }
                    Event::Request(None) => rx_open = false,
                    Event::Cancel | Event::Joined(_) | Event::Timer | Event::Revoked => {}
                }
                continue;
            };
            if req.deadline <= Instant::now() {
                let reply = failure_reply(req.job, req.key, &req.kind, ReprError::Timeout);
                runtime.drop_in_flight();
                deliver(reply, &replies, &runtime).await;
                continue;
            }
            if runtime.request_is_revoked(&req) {
                let reply = failure_reply(req.job, req.key, &req.kind, ReprError::Canceled);
                runtime.drop_in_flight();
                deliver(reply, &replies, &runtime).await;
                continue;
            }
            let meta = ReplyMeta::from_request(&req);
            let deadline = req.deadline;
            let abort_at = deadline + READER_DEADLINE_GRACE;
            let cancel = Arc::new(AtomicBool::new(false));
            let job = req.job;
            let scope = req.key.scope;
            runtime.begin_active_job(job, scope, Arc::clone(&cancel));
            let job_cancel = Arc::clone(&cancel);
            let rt = runtime.clone();
            #[cfg(test)]
            let fault = rt.take_test_worker_fault();
            #[cfg(test)]
            let handle = tokio::spawn(async move {
                match fault {
                    1 => test_panic_fault(),
                    2 => std::future::pending::<ReprReply>().await,
                    4 => {
                        // Simulate a stalled executor whose detached blocking job is still
                        // waiting; it must observe the supervisor/revocation cancel flag.
                        let flag = Arc::clone(&job_cancel);
                        let probe_rt = rt.clone();
                        let _detached = tokio::task::spawn_blocking(move || {
                            let start = Instant::now();
                            while start.elapsed() < Duration::from_secs(5) {
                                if flag.load(Ordering::Relaxed) {
                                    probe_rt.note_test_blocking_cancelled();
                                    return;
                                }
                                std::thread::park_timeout(Duration::from_millis(2));
                            }
                        });
                        std::future::pending::<ReprReply>().await
                    }
                    _ => run_worker_job_with_cancel(req, &rt, Arc::clone(&job_cancel)).await,
                }
            });
            #[cfg(not(test))]
            let handle =
                tokio::spawn(async move { run_worker_job_with_cancel(req, &rt, job_cancel).await });
            running = Some(Running {
                progress: meta,
                handle,
                deadline,
                abort_at,
                cancel,
            });
            continue;
        }

        let Some(r) = running.as_mut() else {
            break;
        };
        let mut wake = r.abort_at;
        for req in pending_fields
            .iter()
            .chain(pending_related.iter())
            .chain(pending_queries.iter())
        {
            wake = wake.min(req.deadline);
        }
        let can_recv = rx_open
            && pending_len(&pending_fields, &pending_related, &pending_queries)
                < REPR_REQUEST_QUEUE;
        let event = {
            let handle = &mut r.handle;
            tokio::select! {
                biased;
                () = token.cancelled() => Event::Cancel,
                () = runtime.revocation_notified() => Event::Revoked,
                req = rx.recv(), if can_recv => Event::Request(req),
                res = handle => Event::Joined(res),
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(wake)) => Event::Timer,
            }
        };
        match event {
            Event::Request(Some(req)) => {
                enqueue(
                    req,
                    &mut pending_fields,
                    &mut pending_related,
                    &mut pending_queries,
                    &runtime,
                );
            }
            Event::Request(None) => rx_open = false,
            Event::Cancel | Event::Timer => {}
            Event::Revoked => {
                if running
                    .as_ref()
                    .is_some_and(|r| runtime.active_job_revoked(r.progress.job, &r.progress.key))
                    && let Some(r) = running.take()
                {
                    r.cancel.store(true, Ordering::Relaxed);
                    runtime.finish_active_job(r.progress.job);
                    r.handle.abort();
                    let _ = r.handle.await;
                    runtime.drop_in_flight();
                    deliver(r.progress.failure(ReprError::Canceled), &replies, &runtime).await;
                }
                expire_revoked(&mut pending_fields, &runtime, &replies).await;
                expire_revoked(&mut pending_related, &runtime, &replies).await;
                expire_revoked(&mut pending_queries, &runtime, &replies).await;
            }
            Event::Joined(result) => {
                if let Some(r) = running.take() {
                    runtime.finish_active_job(r.progress.job);
                    match result {
                        Ok(reply) if Instant::now() < r.deadline => {
                            deliver(reply, &replies, &runtime).await;
                        }
                        Ok(_) => {
                            deliver(r.progress.failure(ReprError::Timeout), &replies, &runtime)
                                .await;
                        }
                        Err(_) => {
                            runtime.drop_in_flight();
                            deliver(r.progress.failure(ReprError::Internal), &replies, &runtime)
                                .await;
                        }
                    }
                }
            }
        }
    }
    debug_assert_eq!(runtime.in_flight(), 0);
}

/// Outer supervisor for the representation worker. `run_worker` already owns each build in an
/// inner task and turns job panics/stalls into typed failures; this loop additionally recovers
/// if the supervisor task itself exits unexpectedly, failing all in-flight cache entries and
/// swapping in a fresh bounded request channel so the next request starts a new worker.
pub async fn run_worker_supervised(
    mut rx: mpsc::Receiver<ReprRequest>,
    replies: mpsc::Sender<BackgroundMsg>,
    token: CancellationToken,
    runtime: RepresentationRuntime,
) {
    loop {
        let child_token = token.child_token();
        let mut child = tokio::spawn(run_worker(
            rx,
            replies.clone(),
            child_token.clone(),
            runtime.clone(),
        ));
        let outcome = tokio::select! {
            biased;
            () = token.cancelled() => {
                child.abort();
                let _ = child.await;
                return;
            }
            outcome = &mut child => outcome,
        };
        child_token.cancel();
        if token.is_cancelled() {
            return;
        }
        runtime.fail_in_flight(ReprError::Internal);
        let (tx, new_rx) = mpsc::channel(REPR_REQUEST_QUEUE);
        runtime.install_worker_sender(Some(tx));
        rx = new_rx;
        tracing::error!(
            panicked = outcome.is_err(),
            error = %ReprError::Internal,
        );
    }
}
