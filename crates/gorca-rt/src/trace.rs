// SPDX-License-Identifier: GPL-3.0-or-later
//! Lock-free event-kind ring for crash reports (ADR-0013 section 2.4).
//!
//! Records only the kind of an event, never a payload, node name, window title or user text. The
//! last [`RING_CAPACITY`] kinds are readable from any thread without locking.

use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};

/// Events kept in the ring (the last 256 kinds).
pub const RING_CAPACITY: usize = 256;

/// Closed set of recorded event kinds.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[repr(u16)]
pub enum EventKind {
    Ingress = 1,
    Focus = 2,
    Present = 3,
    FetchRequest = 4,
    FetchReply = 5,
    SpeechSubmit = 6,
    SpeechEnded = 7,
    Bind = 8,
    Config = 9,
    ExtCall = 10,
    PluginCall = 11,
    Error = 12,
}

impl EventKind {
    pub const fn code(self) -> u16 {
        self as u16
    }

    pub const fn name(self) -> &'static str {
        match self {
            EventKind::Ingress => "ingress",
            EventKind::Focus => "focus",
            EventKind::Present => "present",
            EventKind::FetchRequest => "fetch_request",
            EventKind::FetchReply => "fetch_reply",
            EventKind::SpeechSubmit => "speech_submit",
            EventKind::SpeechEnded => "speech_ended",
            EventKind::Bind => "bind",
            EventKind::Config => "config",
            EventKind::ExtCall => "ext_call",
            EventKind::PluginCall => "plugin_call",
            EventKind::Error => "error",
        }
    }

    /// Name for a stored code (`"unknown"` for a code this build does not know).
    pub fn name_of(code: u16) -> &'static str {
        match code {
            1 => EventKind::Ingress.name(),
            2 => EventKind::Focus.name(),
            3 => EventKind::Present.name(),
            4 => EventKind::FetchRequest.name(),
            5 => EventKind::FetchReply.name(),
            6 => EventKind::SpeechSubmit.name(),
            7 => EventKind::SpeechEnded.name(),
            8 => EventKind::Bind.name(),
            9 => EventKind::Config.name(),
            10 => EventKind::ExtCall.name(),
            11 => EventKind::PluginCall.name(),
            12 => EventKind::Error.name(),
            _ => "unknown",
        }
    }
}

/// A lock-free ring of the last [`RING_CAPACITY`] event kinds.
#[derive(Debug)]
pub struct EventRing {
    slots: [AtomicU16; RING_CAPACITY],
    next: AtomicU64,
}

impl Default for EventRing {
    fn default() -> Self {
        Self::new()
    }
}

/// The process-wide ring the daemon records into and crash reports snapshot.
pub static EVENTS: EventRing = EventRing::new();

impl EventRing {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [const { AtomicU16::new(0) }; RING_CAPACITY],
            next: AtomicU64::new(0),
        }
    }

    /// Record one event kind. Wait-free: one atomic add and one store.
    pub fn record(&self, kind: EventKind) {
        let seq = self.next.fetch_add(1, Ordering::Relaxed);
        let idx = usize::try_from(seq % RING_CAPACITY as u64).unwrap_or(0);
        self.slots[idx].store(kind.code(), Ordering::Release);
    }

    /// The recorded kinds, oldest first, at most [`RING_CAPACITY`].
    #[must_use]
    pub fn snapshot(&self) -> Vec<(u16, &'static str)> {
        let end = self.next.load(Ordering::Acquire);
        let len = usize::try_from(end.min(RING_CAPACITY as u64)).unwrap_or(0);
        let start = end.saturating_sub(len as u64);
        let mut out = Vec::with_capacity(len);
        for seq in start..end {
            let idx = usize::try_from(seq % RING_CAPACITY as u64).unwrap_or(0);
            let code = self.slots[idx].load(Ordering::Acquire);
            if code != 0 {
                out.push((code, EventKind::name_of(code)));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_the_last_capacity_in_order() {
        let ring = EventRing::new();
        for i in 0..(RING_CAPACITY + 10) {
            let kind = if i % 2 == 0 {
                EventKind::Focus
            } else {
                EventKind::Present
            };
            ring.record(kind);
        }
        let snap = ring.snapshot();
        assert_eq!(snap.len(), RING_CAPACITY);
        assert_eq!(snap[0].0, EventKind::Focus.code(), "oldest kept is even");
        assert_eq!(snap[0].1, "focus");
        assert_eq!(snap[1].1, "present");
        assert_eq!(snap.last().unwrap().1, "present");
        assert_eq!(EventKind::name_of(999), "unknown");
    }
}
