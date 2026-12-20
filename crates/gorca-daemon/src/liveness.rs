// SPDX-License-Identifier: GPL-3.0-or-later
//! Liveness supervisor (ADR-0013 section 2.3): one probe round every 250 ms, two consecutive
//! missed rounds abort, and an OS thread outside tokio aborts if the round task itself stalls.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_rt::{CancellationToken, ProbeCall, ProbeHandle, ProbeLane, TaskSet};

use crate::crash::{CrashKind, ReportContext, write_report};
use crate::notify::Notifier;

pub const PROBE_PERIOD: Duration = Duration::from_millis(250);
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(250);
pub const RUNTIME_STALL_ABORT: Duration = Duration::from_millis(1000);
/// Backstop thread check interval.
pub const BACKSTOP_CHECK: Duration = Duration::from_millis(50);

/// Lanes probed by the liveness supervisor. Per-application actors are not probed.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum LaneId {
    Reader,
    Input,
    Speech,
    Drain,
    Ext,
}

impl LaneId {
    pub fn name(self) -> &'static str {
        match self {
            LaneId::Reader => "reader",
            LaneId::Input => "input",
            LaneId::Speech => "speech",
            LaneId::Drain => "drain",
            LaneId::Ext => "ext",
        }
    }
}

/// What one failed round means.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RoundAction {
    Healthy,
    /// First consecutive failed round: log with a backtrace and keep going.
    LogMiss(Vec<LaneId>),
    /// Second consecutive failed round: report and abort.
    Abort(Vec<LaneId>),
}

/// Pure decision: `failed_before` is the streak before this round.
pub fn round_action(failed_before: u32, misses: &[LaneId]) -> RoundAction {
    if misses.is_empty() {
        return RoundAction::Healthy;
    }
    let mut sorted = misses.to_vec();
    sorted.sort();
    sorted.dedup();
    if failed_before.saturating_add(1) >= 2 {
        RoundAction::Abort(sorted)
    } else {
        RoundAction::LogMiss(sorted)
    }
}

/// The last verdict of every probed lane, readable from counters and crash reports.
#[derive(Clone, Debug)]
pub struct Verdicts(Arc<Mutex<Vec<(LaneId, &'static str)>>>);

impl Verdicts {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    fn set(&self, values: &[(LaneId, bool)]) {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.clear();
        for (id, ok) in values {
            g.push((*id, if *ok { "healthy" } else { "missed" }));
        }
    }

    /// `reader=healthy, input=healthy, ...` (non-blocking; empty when busy).
    pub fn text(&self) -> String {
        let Ok(g) = self.0.try_lock() else {
            return String::new();
        };
        let mut out = String::new();
        for (i, (id, v)) in g.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(id.name());
            out.push('=');
            out.push_str(v);
        }
        out
    }
}

pub type StatsFn = Arc<dyn Fn() -> String + Send + Sync>;

struct Entry {
    id: LaneId,
    handle: ProbeHandle,
    gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Entry {
    fn enabled(&self) -> bool {
        self.gate.as_ref().is_none_or(|g| g())
    }
}

/// Builder and owner of the probe handles. Call [`Liveness::spawn`] after wiring.
pub struct Liveness {
    entries: Vec<Entry>,
    state_dir: Option<PathBuf>,
    stats: Option<StatsFn>,
    notifier: Notifier,
    verdicts: Verdicts,
}

/// Stops the OS backstop thread on clean shutdown.
pub struct LivenessStop {
    stopping: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LivenessStop {
    pub fn stop(mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Liveness {
    pub fn new(state_dir: Option<PathBuf>, notifier: Notifier) -> Self {
        Self {
            entries: Vec::new(),
            state_dir,
            stats: None,
            notifier,
            verdicts: Verdicts::new(),
        }
    }

    #[must_use]
    pub fn with_stats(mut self, stats: StatsFn) -> Self {
        self.stats = Some(stats);
        self
    }

    pub fn verdicts(&self) -> Verdicts {
        self.verdicts.clone()
    }

    /// Register an always-probed lane and return its answering half.
    pub fn lane(&mut self, id: LaneId) -> ProbeLane {
        let (handle, lane) = ProbeHandle::channel(id.name());
        self.entries.push(Entry {
            id,
            handle,
            gate: None,
        });
        lane
    }

    /// Register a lane probed only while `gate` returns true (e.g. the drain once its match
    /// rules are installed, so a missing accessibility bus does not abort the daemon).
    pub fn lane_gated(
        &mut self,
        id: LaneId,
        gate: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> ProbeLane {
        let (handle, lane) = ProbeHandle::channel(id.name());
        self.entries.push(Entry {
            id,
            handle,
            gate: Some(gate),
        });
        lane
    }

    /// Spawn the round task in `tasks` and the OS backstop thread.
    pub fn spawn(self, tasks: &mut TaskSet, shutdown: &CancellationToken) -> LivenessStop {
        let base = Instant::now();
        let last_round_ms = Arc::new(AtomicU64::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let state = BackstopState {
            base,
            last_round_ms: Arc::clone(&last_round_ms),
            stopping: Arc::clone(&stopping),
            state_dir: self.state_dir.clone(),
            stats: self.stats.clone(),
            verdicts: self.verdicts.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("gorca-watchdog".to_owned())
            .spawn(move || backstop(&state))
            .ok();
        let Liveness {
            entries,
            state_dir,
            stats,
            notifier,
            verdicts,
        } = self;
        tasks.spawn(
            "liveness",
            run_rounds(
                entries,
                state_dir,
                stats,
                notifier,
                verdicts,
                last_round_ms,
                Arc::clone(&stopping),
                base,
                shutdown.child_token(),
            ),
        );
        LivenessStop { stopping, thread }
    }
}

struct BackstopState {
    base: Instant,
    last_round_ms: Arc<AtomicU64>,
    stopping: Arc<AtomicBool>,
    state_dir: Option<PathBuf>,
    stats: Option<StatsFn>,
    verdicts: Verdicts,
}

fn stats_text(stats: Option<&StatsFn>) -> String {
    stats.map_or_else(String::new, |f| f())
}

#[allow(clippy::disallowed_methods)] // an OS thread outside tokio (ADR-0013 section 2.4)
fn backstop(state: &BackstopState) {
    loop {
        if state.stopping.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(BACKSTOP_CHECK);
        if state.stopping.load(Ordering::Acquire) {
            return;
        }
        let elapsed = u64::try_from(state.base.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last = state.last_round_ms.load(Ordering::Acquire);
        if elapsed.saturating_sub(last)
            > u64::try_from(RUNTIME_STALL_ABORT.as_millis()).unwrap_or(1000)
        {
            let stats = stats_text(state.stats.as_ref());
            let verdicts = state.verdicts.text();
            let ctx = ReportContext {
                lane: Some("runtime"),
                message: Some("no liveness round completed within the backstop deadline"),
                stats: Some(&stats),
                verdicts: Some(&verdicts),
            };
            tracing::error!(
                lane = "runtime",
                stats = %stats,
                verdicts = %verdicts,
                "runtime stall: liveness round task did not complete in time; aborting"
            );
            let _ = write_report(state.state_dir.as_deref(), CrashKind::Stall, &ctx);
            std::process::abort();
        }
    }
}

/// One probe round for the test-visible round engine: begin probes for gated lanes, wait until
/// the shared deadline, return `(missed_lanes, per_lane_results)`.
async fn run_one_round(entries: &[Entry]) -> (Vec<LaneId>, Vec<(LaneId, bool)>) {
    let mut calls: Vec<(LaneId, ProbeCall, Option<bool>)> = Vec::new();
    let mut results: Vec<(LaneId, bool)> = Vec::new();
    let mut misses: Vec<LaneId> = Vec::new();
    for e in entries {
        if !e.enabled() {
            continue;
        }
        if let Ok(call) = e.handle.begin() {
            calls.push((e.id, call, None));
        } else {
            misses.push(e.id);
            results.push((e.id, false));
        }
    }
    let deadline = tokio::time::Instant::now() + PROBE_TIMEOUT;
    loop {
        let mut all_done = true;
        for (_, call, slot) in &mut calls {
            if slot.is_none() {
                match call.poll() {
                    Some(answered) => *slot = Some(answered),
                    None => all_done = false,
                }
            }
        }
        if all_done {
            break;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let step = (now + Duration::from_millis(4)).min(deadline);
        tokio::time::sleep_until(step).await;
    }
    for (id, call, slot) in &mut calls {
        let answered = slot.unwrap_or(false);
        if !answered {
            call.cancel();
            misses.push(*id);
        }
        results.push((*id, answered));
    }
    (misses, results)
}

#[allow(clippy::too_many_arguments)] // owned state of the single liveness task
async fn run_rounds(
    entries: Vec<Entry>,
    state_dir: Option<PathBuf>,
    stats: Option<StatsFn>,
    notifier: Notifier,
    verdicts: Verdicts,
    last_round_ms: Arc<AtomicU64>,
    stopping: Arc<AtomicBool>,
    base: Instant,
    shutdown: CancellationToken,
) {
    let mut interval = tokio::time::interval(PROBE_PERIOD);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut failed_rounds: u32 = 0;
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                stopping.store(true, Ordering::Release);
                return;
            }
            _ = interval.tick() => {}
        }
        let (misses, results) = run_one_round(&entries).await;
        let verdict_text = {
            verdicts.set(&results);
            verdicts.text()
        };
        let stamp = u64::try_from(base.elapsed().as_millis()).unwrap_or(u64::MAX);
        last_round_ms.store(stamp, Ordering::Release);
        let action = round_action(failed_rounds, &misses);
        failed_rounds = if misses.is_empty() {
            0
        } else {
            failed_rounds.saturating_add(1)
        };
        match action {
            RoundAction::Healthy => {
                notifier.watchdog_ping();
            }
            RoundAction::LogMiss(m) => {
                let bt = std::backtrace::Backtrace::force_capture();
                let stats = stats_text(stats.as_ref());
                tracing::error!(
                    lanes = ?m,
                    stats = %stats,
                    verdicts = %verdict_text,
                    backtrace = %bt,
                    "liveness probe missed; will abort if the next round also misses"
                );
            }
            RoundAction::Abort(m) => {
                let names: Vec<&str> = m.iter().map(|id| id.name()).collect();
                let lane = names.join(",");
                let bt = std::backtrace::Backtrace::force_capture();
                let stats = stats_text(stats.as_ref());
                tracing::error!(
                    lanes = ?m,
                    stats = %stats,
                    verdicts = %verdict_text,
                    backtrace = %bt,
                    "liveness probes missed twice in a row; aborting"
                );
                let ctx = ReportContext {
                    lane: Some(&lane),
                    message: Some("two consecutive liveness probe rounds failed"),
                    stats: Some(&stats),
                    verdicts: Some(&verdict_text),
                };
                let _ = write_report(state_dir.as_deref(), CrashKind::Stall, &ctx);
                stopping.store(true, Ordering::Release);
                std::process::abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_consecutive_missed_rounds_abort_and_a_clean_round_resets() {
        assert_eq!(round_action(0, &[]), RoundAction::Healthy);
        assert_eq!(
            round_action(0, &[LaneId::Reader]),
            RoundAction::LogMiss(vec![LaneId::Reader])
        );
        assert_eq!(
            round_action(1, &[LaneId::Reader]),
            RoundAction::Abort(vec![LaneId::Reader])
        );
        assert_eq!(round_action(1, &[]), RoundAction::Healthy);
        // Several lanes are reported sorted and deduplicated.
        assert_eq!(
            round_action(1, &[LaneId::Speech, LaneId::Reader, LaneId::Speech]),
            RoundAction::Abort(vec![LaneId::Reader, LaneId::Speech])
        );
    }

    struct Gate(std::sync::atomic::AtomicBool);
    impl Gate {
        fn open(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }

    #[tokio::test]
    async fn a_gated_lane_answers_a_round_and_a_closed_gate_skips_it() {
        let mut l = Liveness::new(None, Notifier::noop());
        let gate = Arc::new(Gate(std::sync::atomic::AtomicBool::new(true)));
        let g2 = Arc::clone(&gate);
        let lane = l.lane_gated(LaneId::Drain, Arc::new(move || g2.open()));
        let responder = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = lane.wait() => { lane.answer(); }
                    () = tokio::time::sleep(Duration::from_millis(500)) => return,
                }
            }
        });
        let (misses, results) = run_one_round(&l.entries).await;
        assert!(misses.is_empty());
        assert_eq!(results, vec![(LaneId::Drain, true)]);
        gate.0.store(false, Ordering::Release);
        let (misses, results) = run_one_round(&l.entries).await;
        assert!(misses.is_empty());
        assert!(results.is_empty());
        responder.abort();
    }

    #[tokio::test]
    async fn an_unanswered_lane_misses_after_the_probe_timeout() {
        let mut l = Liveness::new(None, Notifier::noop());
        let _lane = l.lane(LaneId::Ext);
        let start = Instant::now();
        // Put the lane in the test-stall state for this round by holding it: the lane never
        // calls answer(), so the round times out.
        let (misses, results) = run_one_round(&l.entries).await;
        assert_eq!(misses, vec![LaneId::Ext]);
        assert_eq!(results, vec![(LaneId::Ext, false)]);
        assert!(start.elapsed() >= PROBE_TIMEOUT, "{:?}", start.elapsed());
        // The slot was cancelled: the next round can begin a fresh probe.
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
