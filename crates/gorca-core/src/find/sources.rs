// SPDX-License-Identifier: GPL-3.0-or-later
//! Background find jobs: at most one find job runs at a time; a newer job replaces a queued one
//! and supersedes the running one by generation (ADR-0034 §2.10). The worker is owned by
//! [`super::FindState`] and never holds a long-lived document snapshot: a cold build takes the
//! snapshot inside the job, builds the index and drops it before the search and the reply.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gorca_doc::web::DocRead;
use gorca_rt::mpsc;

use super::{
    FindDir, FindIndex, FindOutcome, FindSurface, build_doc_index, build_review_index, lock,
};

/// What the worker sends back to the Reader.
#[derive(Debug)]
pub struct FindDone {
    pub generation: u64,
    pub surface: FindSurface,
    /// A newly built index to cache (cold build).
    pub index: Option<Arc<FindIndex>>,
    /// `None`: the search was cancelled or the document revision changed.
    pub outcome: Option<FindOutcome>,
}

/// Where a find job reads its text from.
pub enum FindJobSource {
    /// Cold document index: the snapshot is taken only inside the job and dropped after build.
    Doc { read: DocRead, expected_rev: u64 },
    /// Cold review index: built on the worker with generation cancellation; the line model is
    /// not rebuilt, only folded into the search surface.
    Review {
        model: Arc<crate::review::LineModel>,
        secret_held: bool,
    },
    /// Warm index (document or review): search only.
    Index { index: Arc<FindIndex> },
}

impl fmt::Debug for FindJobSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FindJobSource::Doc { expected_rev, .. } => f
                .debug_struct("Doc")
                .field("expected_rev", expected_rev)
                .finish(),
            FindJobSource::Review { model, secret_held } => f
                .debug_struct("Review")
                .field("lines", &model.lines.len())
                .field("secret_held", secret_held)
                .finish(),
            FindJobSource::Index { index } => f
                .debug_struct("Index")
                .field("folded", &index.folded_scalars())
                .finish(),
        }
    }
}

/// One background find request.
pub struct FindJob {
    pub generation: u64,
    pub surface: FindSurface,
    pub cancel: Arc<AtomicU64>,
    pub folded_query: String,
    pub dir: FindDir,
    pub origin: u32,
    pub skip_origin: bool,
    pub want_count: bool,
    pub source: FindJobSource,
    pub listener: Arc<dyn FindListener>,
}

impl fmt::Debug for FindJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FindJob")
            .field("generation", &self.generation)
            .field("surface", &self.surface)
            .field("dir", &self.dir)
            .field("origin", &self.origin)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl FindJob {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) != self.generation
    }

    fn execute(self) {
        let cold = matches!(
            self.source,
            FindJobSource::Doc { .. } | FindJobSource::Review { .. }
        );
        let index = match &self.source {
            FindJobSource::Doc { read, expected_rev } => {
                let snap = read.snapshot();
                if self.cancelled() {
                    return;
                }
                if snap.revision() != *expected_rev {
                    self.reply(None, None);
                    return;
                }
                let Some(index) = build_doc_index(&snap, &self.cancel, self.generation) else {
                    return;
                };
                // Release the snapshot before searching and replying.
                drop(snap);
                if self.cancelled() {
                    return;
                }
                Arc::new(index)
            }
            FindJobSource::Review { model, secret_held } => {
                if self.cancelled() {
                    return;
                }
                // Bounded by MAX_INDEX_SCALARS and generation checks every 64 lines.
                let Some(index) =
                    build_review_index(model, *secret_held, &self.cancel, self.generation)
                else {
                    return;
                };
                if self.cancelled() {
                    return;
                }
                Arc::new(index)
            }
            FindJobSource::Index { index } => {
                if self.cancelled() {
                    return;
                }
                Arc::clone(index)
            }
        };
        let outcome = index.search_folded(
            &self.folded_query,
            self.origin,
            self.dir,
            self.skip_origin,
            self.want_count,
            &self.cancel,
            self.generation,
        );
        let Some(outcome) = outcome else {
            return;
        };
        let new_index = if cold { Some(index) } else { None };
        self.reply(new_index, Some(outcome));
    }

    fn reply(&self, index: Option<Arc<FindIndex>>, outcome: Option<FindOutcome>) {
        self.listener.done(FindDone {
            generation: self.generation,
            surface: self.surface,
            index,
            outcome,
        });
    }
}

/// Destination of a finished find job.
pub trait FindListener: Send + Sync {
    fn done(&self, msg: FindDone);
}

impl<F: Fn(FindDone) + Send + Sync> FindListener for F {
    fn done(&self, msg: FindDone) {
        self(msg);
    }
}

/// How long a completed find result waits for room in the bounded Reader channel before it
/// gives up and logs an overload drop. The worker is off the Reader thread, so a short bounded
/// wait lets the Reader drain a burst without ever making a result disappear silently.
const DONE_SEND_TIMEOUT: Duration = Duration::from_millis(100);

/// The runtime's bounded-channel listener: results are messages to the Reader actor.
#[derive(Debug)]
pub struct ChannelFindListener {
    tx: mpsc::Sender<FindDone>,
    dropped: AtomicU64,
}

impl ChannelFindListener {
    pub fn new(tx: mpsc::Sender<FindDone>) -> Self {
        Self {
            tx,
            dropped: AtomicU64::new(0),
        }
    }

    /// Results that could not be delivered because the channel stayed full or closed.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl FindListener for ChannelFindListener {
    fn done(&self, mut msg: FindDone) {
        let generation = msg.generation;
        let deadline = Instant::now() + DONE_SEND_TIMEOUT;
        loop {
            match self.tx.try_send(msg) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    tracing::debug!(generation, "find result channel closed; result dropped");
                    return;
                }
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    if Instant::now() >= deadline {
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(generation, "find result channel full; result dropped");
                        return;
                    }
                    msg = returned;
                    // Off the Reader thread; park briefly instead of spinning.
                    std::thread::park_timeout(Duration::from_millis(1));
                }
            }
        }
    }
}

/// Serializes find jobs: one running, a newer queued job replaces an older one.
#[derive(Default)]
pub struct FindWorker {
    state: Mutex<WorkerState>,
}

#[derive(Default)]
struct WorkerState {
    running: bool,
    queued: Option<FindJob>,
}

impl fmt::Debug for FindWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let st = lock(&self.state);
        f.debug_struct("FindWorker")
            .field("running", &st.running)
            .field("queued", &st.queued.is_some())
            .finish()
    }
}

impl FindWorker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue `job`. A job already queued and not yet started is dropped (superseded); the
    /// generation makes the running one stop early.
    pub fn submit(self: &Arc<Self>, job: FindJob) {
        {
            let mut st = lock(&self.state);
            st.queued = Some(job);
            if st.running {
                return;
            }
            st.running = true;
        }
        let worker = Arc::clone(self);
        let run = move || worker.run();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            drop(handle.spawn_blocking(run));
        } else if std::thread::Builder::new()
            .name("gorca-find".to_owned())
            .spawn(run)
            .is_err()
        {
            // Last resort: run inline (no runtime and no thread available). Correctness is kept;
            // the Reader only stalls in an environment that cannot spawn any worker.
            Arc::clone(self).run();
        }
    }

    fn run(self: Arc<Self>) {
        loop {
            let job = {
                let mut st = lock(&self.state);
                let Some(j) = st.queued.take() else {
                    st.running = false;
                    return;
                };
                j
            };
            job.execute();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn done(generation: u64) -> FindDone {
        FindDone {
            generation,
            surface: FindSurface::Doc {
                doc: gorca_model::DocId(1),
                rev: 1,
            },
            index: None,
            outcome: None,
        }
    }

    #[test]
    fn a_full_channel_waits_briefly_logs_and_counts_a_drop_instead_of_silence() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(done(1)).expect("first fills the channel");
        let listener = ChannelFindListener::new(tx);
        let start = Instant::now();
        listener.done(done(2));
        let waited = start.elapsed();
        assert_eq!(listener.dropped(), 1);
        assert!(waited >= DONE_SEND_TIMEOUT, "{waited:?}");
        assert!(
            waited < DONE_SEND_TIMEOUT + Duration::from_secs(1),
            "{waited:?}"
        );
        // Once the Reader drains a message, the next result is delivered.
        let first = rx.try_recv().expect("queued result");
        assert_eq!(first.generation, 1);
        listener.done(done(3));
        assert_eq!(listener.dropped(), 1);
        let next = rx.try_recv().expect("delivered result");
        assert_eq!(next.generation, 3);
        // A closed channel is counted too, never a panic.
        drop(rx);
        listener.done(done(4));
        assert_eq!(listener.dropped(), 2);
    }
}
