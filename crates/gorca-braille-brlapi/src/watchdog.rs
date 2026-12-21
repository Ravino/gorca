// SPDX-License-Identifier: GPL-3.0-or-later
//! Hard deadlines and timers of the braille helper client (ADR-0009 section 8.2, 6.5).
//!
//! The client enforces every deadline itself and kills only the helper child it spawned. This
//! module is the pure timing state; the service drives it with real monotonic instants.

use std::time::{Duration, Instant};

use gorca_braille::present::PresentId;

/// `Hello` must arrive within this long after spawning the helper.
pub const HELLO_DEADLINE: Duration = Duration::from_millis(300);
/// `Shown` must arrive within this long of a `Show` sent to a Ready helper.
pub const SHOWN_DEADLINE: Duration = Duration::from_millis(100);
/// Liveness `Ping` interval while the helper process is alive.
pub const PING_INTERVAL: Duration = Duration::from_millis(500);
/// `Pong` must arrive within this long of a `Ping`.
pub const PONG_DEADLINE: Duration = Duration::from_secs(1);
/// Grace given to the helper to exit after its stdin closes before it is killed.
pub const KILL_GRACE: Duration = Duration::from_millis(200);
/// Loss shorter than this produces no DisplayLost/DisplayConnected notices.
pub const LOSS_GRACE: Duration = Duration::from_secs(2);
/// A helper healthy this long resets the restart backoff.
pub const HEALTHY_RESET: Duration = Duration::from_secs(5);

/// Respawn backoff after a killed or crashed helper: 100, 200, 400, then 1 s cap.
#[must_use]
pub const fn restart_backoff_ms(attempt: u8) -> u64 {
    match attempt {
        0 | 1 => 100,
        2 => 200,
        3 => 400,
        _ => 1000,
    }
}

/// A missed client-side deadline.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WatchdogMiss {
    /// The helper did not complete the protocol handshake in time.
    Hello,
    /// A ready display did not acknowledge a frame within the write deadline.
    Shown(PresentId),
    /// Two pings went unanswered.
    Pong,
}

/// Timing state of one helper process. Cleared on every spawn/stop.
#[derive(Clone, Debug, Default)]
pub struct Watchdog {
    hello_due: Option<Instant>,
    hello_done: bool,
    shown: Option<(PresentId, Instant)>,
    ping_at: Option<Instant>,
    pong_due: Option<Instant>,
}

impl Watchdog {
    /// A fresh watchdog with no deadlines armed.
    #[must_use]
    pub fn new() -> Watchdog {
        Watchdog::default()
    }

    /// The helper process was spawned: `Hello` is due in [`HELLO_DEADLINE`] and the first
    /// liveness ping is armed too.
    pub fn on_spawn(&mut self, now: Instant) {
        self.hello_due = Some(now + HELLO_DEADLINE);
        self.hello_done = false;
        self.shown = None;
        self.ping_at = Some(now + PING_INTERVAL);
        self.pong_due = None;
    }

    /// The helper sent `Hello`: only liveness deadlines remain.
    pub fn on_hello(&mut self, now: Instant) {
        self.hello_due = None;
        self.hello_done = true;
        self.ping_at = Some(now + PING_INTERVAL);
        self.pong_due = None;
    }

    /// A `Show` was written to a Ready helper: `Shown` for `id` is due within [`SHOWN_DEADLINE`].
    pub fn on_show_sent(&mut self, id: PresentId, ready: bool, now: Instant) {
        self.shown = ready.then(|| (id, now + SHOWN_DEADLINE));
    }

    /// A `Shown` arrived. Returns true when it acknowledged the outstanding frame.
    pub fn on_shown(&mut self, id: PresentId) -> bool {
        if self.shown.is_some_and(|(want, _)| want == id) {
            self.shown = None;
            true
        } else {
            false
        }
    }

    /// A `Ping` was written: `Pong` is due within [`PONG_DEADLINE`] and the next ping is
    /// scheduled in [`PING_INTERVAL`].
    pub fn on_ping_sent(&mut self, now: Instant) {
        self.pong_due = Some(now + PONG_DEADLINE);
        self.ping_at = Some(now + PING_INTERVAL);
    }

    /// A `Pong` arrived.
    pub fn on_pong(&mut self) {
        self.pong_due = None;
    }

    /// Stop tracking (helper stopped or killed).
    pub fn on_stop(&mut self) {
        *self = Watchdog::new();
    }

    /// True once the handshake completed.
    #[must_use]
    pub fn hello_done(&self) -> bool {
        self.hello_done
    }

    /// True while a `Shown` is outstanding.
    #[must_use]
    pub fn shown_pending(&self) -> bool {
        self.shown.is_some()
    }

    /// The next timer instant, if any.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        [
            self.hello_due,
            self.shown.map(|(_, at)| at),
            self.ping_at,
            self.pong_due,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// True when a `Ping` is due at `now` (and no pong is outstanding).
    #[must_use]
    pub fn ping_due(&self, now: Instant) -> bool {
        self.hello_done && self.pong_due.is_none() && self.ping_at.is_some_and(|at| now >= at)
    }

    /// The deadline that expired at `now`, if any. Liveness (pong) is checked before hello and
    /// shown; an expired deadline is returned once and cleared.
    pub fn poll(&mut self, now: Instant) -> Option<WatchdogMiss> {
        if self.pong_due.is_some_and(|at| now >= at) {
            self.pong_due = None;
            self.ping_at = None;
            return Some(WatchdogMiss::Pong);
        }
        if self.hello_due.is_some_and(|at| now >= at) {
            self.hello_due = None;
            return Some(WatchdogMiss::Hello);
        }
        if let Some((id, at)) = self.shown
            && now >= at
        {
            self.shown = None;
            return Some(WatchdogMiss::Shown(id));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_100_200_400_then_1000() {
        assert_eq!(restart_backoff_ms(0), 100);
        assert_eq!(restart_backoff_ms(1), 100);
        assert_eq!(restart_backoff_ms(2), 200);
        assert_eq!(restart_backoff_ms(3), 400);
        assert_eq!(restart_backoff_ms(4), 1000);
        assert_eq!(restart_backoff_ms(255), 1000);
    }

    #[test]
    fn hello_deadline_fires_after_300ms_unless_hello_arrives() {
        let t0 = Instant::now();
        let mut w = Watchdog::new();
        w.on_spawn(t0);
        assert_eq!(w.poll(t0 + Duration::from_millis(299)), None);
        w.on_hello(t0 + Duration::from_millis(100));
        assert_eq!(w.poll(t0 + Duration::from_millis(400)), None);
        assert!(w.hello_done());

        let mut w2 = Watchdog::new();
        w2.on_spawn(t0);
        assert_eq!(
            w2.poll(t0 + Duration::from_millis(300)),
            Some(WatchdogMiss::Hello)
        );
    }

    #[test]
    fn shown_deadline_only_for_a_ready_helper_and_only_the_newest_id() {
        let t0 = Instant::now();
        let mut w = Watchdog::new();
        w.on_spawn(t0);
        w.on_hello(t0);
        w.on_show_sent(PresentId(3), false, t0);
        assert_eq!(w.poll(t0 + Duration::from_millis(500)), None);

        w.on_show_sent(PresentId(4), true, t0);
        assert!(w.shown_pending());
        assert!(!w.on_shown(PresentId(3)), "an older Shown does not ack");
        assert!(w.shown_pending());
        assert_eq!(
            w.poll(t0 + SHOWN_DEADLINE),
            Some(WatchdogMiss::Shown(PresentId(4)))
        );
        assert!(!w.shown_pending());
    }

    #[test]
    fn pong_deadline_is_one_second_and_pings_every_500ms() {
        let t0 = Instant::now();
        let mut w = Watchdog::new();
        w.on_spawn(t0);
        w.on_hello(t0);
        assert!(!w.ping_due(t0 + Duration::from_millis(499)));
        assert!(w.ping_due(t0 + PING_INTERVAL));
        w.on_ping_sent(t0 + PING_INTERVAL);
        assert_eq!(w.poll(t0 + Duration::from_millis(1499)), None);
        assert_eq!(
            w.poll(t0 + Duration::from_millis(1500)),
            Some(WatchdogMiss::Pong)
        );
        // A pong cancels the deadline but keeps liveness pinging.
        w.on_pong();
        assert_eq!(w.poll(t0 + Duration::from_secs(10)), None);
    }

    #[test]
    fn stop_clears_every_deadline() {
        let t0 = Instant::now();
        let mut w = Watchdog::new();
        w.on_spawn(t0);
        w.on_stop();
        assert!(w.next_deadline().is_none());
        assert_eq!(w.poll(t0 + Duration::from_secs(5)), None);
    }
}
