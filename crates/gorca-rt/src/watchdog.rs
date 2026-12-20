// SPDX-License-Identifier: GPL-3.0-or-later
//! Watchdog heartbeat (ADR-0001 section 6.6). A lane records progress; an OS thread outside
//! tokio evaluates it. A stall over 250 ms with a non-empty queue is logged; over 2 s it
//! triggers a supervised restart.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, oneshot};

pub const STALL_LOG_AFTER: Duration = Duration::from_millis(250);
pub const STALL_RESTART_AFTER: Duration = Duration::from_secs(2);

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LaneVerdict {
    Healthy,
    /// Log with a backtrace.
    Stalled,
    /// Supervised restart.
    Restart,
}

/// Lock-free progress record written by a lane, read by the watchdog.
#[derive(Debug)]
pub struct Heartbeat {
    base: Instant,
    last_progress_ns: AtomicU64,
    queued: AtomicU32,
}

impl Heartbeat {
    pub fn new(now: Instant) -> Self {
        Self {
            base: now,
            last_progress_ns: AtomicU64::new(0),
            queued: AtomicU32::new(0),
        }
    }

    /// Called by the lane after each processed item.
    pub fn beat(&self, now: Instant) {
        let ns =
            u64::try_from(now.saturating_duration_since(self.base).as_nanos()).unwrap_or(u64::MAX);
        self.last_progress_ns.fetch_max(ns, Ordering::Release);
    }

    /// Called by the lane: items waiting in its queue.
    pub fn set_queued(&self, n: u32) {
        self.queued.store(n, Ordering::Release);
    }

    /// Time since the last processed item while the queue is non-empty; an idle lane is healthy.
    pub fn verdict(&self, now: Instant) -> LaneVerdict {
        if self.queued.load(Ordering::Acquire) == 0 {
            return LaneVerdict::Healthy;
        }
        let last = self.base + Duration::from_nanos(self.last_progress_ns.load(Ordering::Acquire));
        let since = now.saturating_duration_since(last);
        if since > STALL_RESTART_AFTER {
            LaneVerdict::Restart
        } else if since > STALL_LOG_AFTER {
            LaneVerdict::Stalled
        } else {
            LaneVerdict::Healthy
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_lane_is_healthy_however_long_it_waits() {
        let t0 = Instant::now();
        let h = Heartbeat::new(t0);
        assert_eq!(
            h.verdict(t0 + Duration::from_secs(60)),
            LaneVerdict::Healthy
        );
    }

    #[test]
    fn stall_thresholds() {
        let t0 = Instant::now();
        let h = Heartbeat::new(t0);
        h.set_queued(3);
        h.beat(t0 + Duration::from_millis(10));
        assert_eq!(
            h.verdict(t0 + Duration::from_millis(200)),
            LaneVerdict::Healthy
        );
        assert_eq!(
            h.verdict(t0 + Duration::from_millis(300)),
            LaneVerdict::Stalled
        );
        assert_eq!(
            h.verdict(t0 + Duration::from_millis(2100)),
            LaneVerdict::Restart
        );
        h.beat(t0 + Duration::from_millis(2100));
        assert_eq!(
            h.verdict(t0 + Duration::from_millis(2150)),
            LaneVerdict::Healthy
        );
    }
}

// ---- lane probes (ADR-0013 section 2.3) -----------------------------------------------------

/// Why a probe did not answer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProbeMiss {
    /// A previous probe is still outstanding: the lane did not turn.
    Busy,
    /// The lane did not answer within the probe deadline.
    Timeout,
}

struct Waiter {
    id: u64,
    tx: oneshot::Sender<()>,
}

struct ProbeInner {
    waiter: Mutex<Option<Waiter>>,
    wake: Notify,
    next_id: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Test-only stall configuration (`GORCA_TEST_STALL=<lane>[:ms]`). Set once at daemon start.
struct TestStall {
    lane: String,
    ms: Option<u64>,
    at: Instant,
}

static TEST_STALL: OnceLock<TestStall> = OnceLock::new();
static TEST_PANIC: OnceLock<String> = OnceLock::new();
static TEST_PANIC_FIRED: AtomicBool = AtomicBool::new(false);

/// Test knob: make the named lane stop answering probes (forever when `ms` is `None`).
pub fn set_test_stall(lane: &str, ms: Option<u64>) {
    let _ = TEST_STALL.set(TestStall {
        lane: lane.to_owned(),
        ms,
        at: Instant::now(),
    });
}

/// Test knob: panic once in the named lane (`GORCA_TEST_PANIC=<lane>`).
pub fn set_test_panic(lane: &str) {
    TEST_PANIC_FIRED.store(false, Ordering::Relaxed);
    let _ = TEST_PANIC.set(lane.to_owned());
}

#[derive(Copy, Clone, Debug)]
enum StallMode {
    Off,
    Forever,
    Until(Instant),
}

/// The liveness side of a lane probe: sends probes to one lane loop.
#[derive(Clone, Debug)]
pub struct ProbeHandle {
    inner: Arc<ProbeInner>,
}

/// The lane side of a probe: answers probes from its own loop, highest priority.
#[derive(Clone, Debug)]
pub struct ProbeLane {
    inner: Arc<ProbeInner>,
    name: &'static str,
    stall: StallMode,
    test_panic: bool,
}

impl std::fmt::Debug for ProbeInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeInner").finish_non_exhaustive()
    }
}

impl ProbeHandle {
    /// Create a probe pair for `lane` (its `LaneId` name: reader, input, speech, drain, ext).
    pub fn channel(lane: &'static str) -> (Self, ProbeLane) {
        let inner = Arc::new(ProbeInner {
            waiter: Mutex::new(None),
            wake: Notify::new(),
            next_id: AtomicU64::new(1),
        });
        let stall = match TEST_STALL.get() {
            Some(t) if t.lane == lane => match t.ms {
                Some(ms) => StallMode::Until(t.at + Duration::from_millis(ms)),
                None => StallMode::Forever,
            },
            _ => StallMode::Off,
        };
        let test_panic = TEST_PANIC.get().is_some_and(|l| l == lane);
        (
            Self {
                inner: Arc::clone(&inner),
            },
            ProbeLane {
                inner,
                name: lane,
                stall,
                test_panic,
            },
        )
    }

    /// Register one probe and wake the lane. `None` when a probe is already outstanding.
    pub fn begin(&self) -> Result<ProbeCall, ProbeMiss> {
        let (tx, rx) = oneshot::channel();
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut w = lock(&self.inner.waiter);
            if w.is_some() {
                return Err(ProbeMiss::Busy);
            }
            *w = Some(Waiter { id, tx });
        }
        self.inner.wake.notify_one();
        Ok(ProbeCall {
            inner: Arc::clone(&self.inner),
            id,
            rx,
        })
    }

    /// Send one probe and wait up to `timeout` for the lane's answer.
    pub async fn ping(&self, timeout: Duration) -> Result<(), ProbeMiss> {
        let call = self.begin()?;
        let deadline = tokio::time::Instant::now() + timeout;
        if call.wait_until(deadline).await {
            Ok(())
        } else {
            Err(ProbeMiss::Timeout)
        }
    }
}

/// One outstanding probe on the liveness side.
#[derive(Debug)]
pub struct ProbeCall {
    inner: Arc<ProbeInner>,
    id: u64,
    rx: oneshot::Receiver<()>,
}

impl ProbeCall {
    /// Wait for the answer until `deadline`; clears the waiter slot on timeout.
    pub async fn wait_until(self, deadline: tokio::time::Instant) -> bool {
        let ProbeCall { inner, id, rx } = self;
        if let Ok(Ok(())) = tokio::time::timeout_at(deadline, rx).await {
            true
        } else {
            let mut w = lock(&inner.waiter);
            if w.as_ref().is_some_and(|w| w.id == id) {
                *w = None;
            }
            false
        }
    }

    /// Non-blocking poll for a concurrent round: `Some(true)` answered, `Some(false)` closed,
    /// `None` still waiting.
    pub fn poll(&mut self) -> Option<bool> {
        match self.rx.try_recv() {
            Ok(()) => Some(true),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(false),
        }
    }

    /// Give up on the probe and clear the waiter slot so the next round can start one.
    pub fn cancel(&mut self) {
        let mut w = lock(&self.inner.waiter);
        if w.as_ref().is_some_and(|w| w.id == self.id) {
            *w = None;
        }
    }
}

impl ProbeLane {
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// True while the test stall knob holds this lane's probes back.
    pub fn stalled(&self) -> bool {
        match self.stall {
            StallMode::Off => false,
            StallMode::Forever => true,
            StallMode::Until(until) => Instant::now() < until,
        }
    }

    /// Wait until a probe pings this lane (highest-priority select arm). Always call
    /// [`ProbeLane::answer`] right after.
    pub async fn wait(&self) {
        self.inner.wake.notified().await;
    }

    /// Answer the outstanding probe, if any. A stalled test lane never answers.
    pub fn answer(&self) {
        if self.stalled() {
            return;
        }
        let waiter = lock(&self.inner.waiter).take();
        if let Some(w) = waiter {
            let _ = w.tx.send(());
        }
    }

    /// Sync-lane form (the raw drain thread): answer if a probe is waiting. Returns true when
    /// a probe was answered.
    pub fn try_answer(&self) -> bool {
        if self.stalled() {
            return false;
        }
        let waiter = lock(&self.inner.waiter).take();
        if let Some(w) = waiter {
            let _ = w.tx.send(());
            true
        } else {
            false
        }
    }

    /// Test knob: panic once in this lane when `GORCA_TEST_PANIC=<lane>` names it.
    #[allow(clippy::panic, clippy::manual_assert)]
    pub fn check_test_panic(&self) {
        if self.test_panic && !TEST_PANIC_FIRED.swap(true, Ordering::Relaxed) {
            panic!("injected test panic in the {} lane", self.name);
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[tokio::test]
    async fn probe_round_trips_and_times_out() {
        let (handle, lane) = ProbeHandle::channel("unit-probe");
        let h2 = handle.clone();
        let responder = tokio::spawn(async move {
            tokio::select! {
                biased;
                () = lane.wait() => { lane.answer(); }
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        });
        assert_eq!(handle.ping(Duration::from_millis(200)).await, Ok(()));
        responder.await.unwrap();

        // No lane answer: the probe times out and the slot is cleared for the next probe.
        assert_eq!(
            h2.ping(Duration::from_millis(20)).await,
            Err(ProbeMiss::Timeout)
        );
        assert_eq!(
            handle.ping(Duration::from_millis(20)).await,
            Err(ProbeMiss::Timeout)
        );
    }

    #[tokio::test]
    async fn a_second_probe_while_one_is_outstanding_is_busy() {
        let (handle, lane) = ProbeHandle::channel("unit-busy");
        let first = handle.begin().expect("first");
        assert_eq!(handle.begin().err(), Some(ProbeMiss::Busy));
        lane.answer();
        assert!(
            first
                .wait_until(tokio::time::Instant::now() + Duration::from_millis(100))
                .await
        );
    }

    #[test]
    fn the_stall_knob_holds_probe_answers_back() {
        set_test_stall("unit-stall", None);
        let (handle, lane) = ProbeHandle::channel("unit-stall");
        assert!(lane.stalled());
        let call = handle.begin().expect("begin");
        assert!(!lane.try_answer());
        drop(call);
        let (_, other) = ProbeHandle::channel("unit-other");
        assert!(!other.stalled());
    }
}
