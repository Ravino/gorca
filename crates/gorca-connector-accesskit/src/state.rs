// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared connector counters and close reasons (redacted: counts only, never tree text).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use gorca_sem_accesskit::ApplyStats;

/// A counted session-close reason. Logs carry only the enum name.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum CloseReason {
    PeerClose,
    Eof,
    Shutdown,
    CoreRetired,
    ProtocolError,
    UnsupportedVersion,
    UnknownKind,
    BadFlags,
    Oversize,
    Truncated,
    HelloTimeout,
    HelloInvalid,
    InvalidUpdates,
    Panic,
    Overflow,
    WriterClosed,
    AnnounceFailed,
    WebAppRefused,
}

impl CloseReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            CloseReason::PeerClose => "peer_close",
            CloseReason::Eof => "eof",
            CloseReason::Shutdown => "shutdown",
            CloseReason::CoreRetired => "core_retired",
            CloseReason::ProtocolError => "protocol_error",
            CloseReason::UnsupportedVersion => "unsupported_version",
            CloseReason::UnknownKind => "unknown_kind",
            CloseReason::BadFlags => "bad_flags",
            CloseReason::Oversize => "oversize",
            CloseReason::Truncated => "truncated",
            CloseReason::HelloTimeout => "hello_timeout",
            CloseReason::HelloInvalid => "hello_invalid",
            CloseReason::InvalidUpdates => "invalid_updates",
            CloseReason::Panic => "panic",
            CloseReason::Overflow => "overflow",
            CloseReason::WriterClosed => "writer_closed",
            CloseReason::AnnounceFailed => "announce_failed",
            CloseReason::WebAppRefused => "web_app_refused",
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    bytes_in: AtomicU64,
    connections: AtomicU64,
    active_sessions: AtomicU64,
    protocol_errors: AtomicU64,
    updates_applied: AtomicU64,
    updates_invalid: AtomicU64,
    updates_dropped_stale: AtomicU64,
    stale_reads: AtomicU64,
    session_panics: AtomicU64,
    foreign_uid_peers: AtomicU64,
    actions_sent: AtomicU64,
    snapshot_retries: AtomicU64,
    announce_retries: AtomicU64,
    resync_marked: AtomicU64,
    socket_refused: AtomicU64,
    socket_errors: AtomicU64,
    sessions_refused: AtomicU64,
    updates_budget_exceeded: AtomicU64,
    announcements_withheld: AtomicU64,
    nodes_live: AtomicU64,
    truncated_strings: AtomicU64,
    unknown_state_bits: AtomicU64,
    unmapped_roles: AtomicU64,
    bad_bounds: AtomicU64,
    clamped_offsets: AtomicU64,
    next_session_serial: AtomicU64,
    close_counts: Mutex<HashMap<CloseReason, u64>>,
}

/// Shared connector state that outlives one run of the connector (the daemon supervises and
/// restarts it): counters and the session serial source. Cloning shares it. No tree, no text.
#[derive(Clone, Debug, Default)]
pub struct AccessKitState {
    inner: Arc<Inner>,
}

/// Redacted counters snapshot (no tree text, no labels, no values).
#[derive(Clone, Debug, Default)]
pub struct AccessKitCountersSnapshot {
    pub bytes_in: u64,
    pub connections: u64,
    pub active_sessions: u64,
    pub protocol_errors: u64,
    pub updates_applied: u64,
    pub updates_invalid: u64,
    pub updates_dropped_stale: u64,
    pub stale_reads: u64,
    pub session_panics: u64,
    pub foreign_uid_peers: u64,
    pub actions_sent: u64,
    pub snapshot_retries: u64,
    pub announce_retries: u64,
    pub resync_marked: u64,
    pub socket_refused: u64,
    pub socket_errors: u64,
    pub sessions_refused: u64,
    pub updates_budget_exceeded: u64,
    pub announcements_withheld: u64,
    pub nodes_live: u64,
    pub truncated_strings: u64,
    pub unknown_state_bits: u64,
    pub unmapped_roles: u64,
    pub bad_bounds: u64,
    pub clamped_offsets: u64,
    pub close_counts: BTreeMap<&'static str, u64>,
}

impl AccessKitState {
    /// A fresh state.
    pub fn new() -> AccessKitState {
        AccessKitState::default()
    }

    /// Snapshot all counters.
    pub fn counters(&self) -> AccessKitCountersSnapshot {
        let i = &self.inner;
        let close_counts = i
            .close_counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(r, n)| (r.as_str(), *n))
            .collect();
        AccessKitCountersSnapshot {
            bytes_in: i.bytes_in.load(Ordering::Relaxed),
            connections: i.connections.load(Ordering::Relaxed),
            active_sessions: i.active_sessions.load(Ordering::Relaxed),
            protocol_errors: i.protocol_errors.load(Ordering::Relaxed),
            updates_applied: i.updates_applied.load(Ordering::Relaxed),
            updates_invalid: i.updates_invalid.load(Ordering::Relaxed),
            updates_dropped_stale: i.updates_dropped_stale.load(Ordering::Relaxed),
            stale_reads: i.stale_reads.load(Ordering::Relaxed),
            session_panics: i.session_panics.load(Ordering::Relaxed),
            foreign_uid_peers: i.foreign_uid_peers.load(Ordering::Relaxed),
            actions_sent: i.actions_sent.load(Ordering::Relaxed),
            snapshot_retries: i.snapshot_retries.load(Ordering::Relaxed),
            announce_retries: i.announce_retries.load(Ordering::Relaxed),
            resync_marked: i.resync_marked.load(Ordering::Relaxed),
            socket_refused: i.socket_refused.load(Ordering::Relaxed),
            socket_errors: i.socket_errors.load(Ordering::Relaxed),
            sessions_refused: i.sessions_refused.load(Ordering::Relaxed),
            updates_budget_exceeded: i.updates_budget_exceeded.load(Ordering::Relaxed),
            announcements_withheld: i.announcements_withheld.load(Ordering::Relaxed),
            nodes_live: i.nodes_live.load(Ordering::Relaxed),
            truncated_strings: i.truncated_strings.load(Ordering::Relaxed),
            unknown_state_bits: i.unknown_state_bits.load(Ordering::Relaxed),
            unmapped_roles: i.unmapped_roles.load(Ordering::Relaxed),
            bad_bounds: i.bad_bounds.load(Ordering::Relaxed),
            clamped_offsets: i.clamped_offsets.load(Ordering::Relaxed),
            close_counts,
        }
    }

    /// Number of sessions closed for `reason`.
    pub fn close_reason_count(&self, reason: CloseReason) -> u64 {
        self.inner
            .close_counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&reason)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn next_session_serial(&self) -> u64 {
        self.inner
            .next_session_serial
            .fetch_add(1, Ordering::Relaxed)
            + 1
    }

    pub(crate) fn bump_connections(&self) {
        self.inner.connections.fetch_add(1, Ordering::Relaxed);
        self.inner.active_sessions.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_session_closed(&self, reason: CloseReason) {
        self.inner.active_sessions.fetch_sub(1, Ordering::Relaxed);
        let mut m = self
            .inner
            .close_counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *m.entry(reason).or_insert(0) += 1;
    }

    pub(crate) fn bump_bytes(&self, n: u64) {
        self.inner.bytes_in.fetch_add(n, Ordering::Relaxed);
    }

    pub(crate) fn bump_protocol_error(&self) {
        self.inner.protocol_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_updates_applied(&self) {
        self.inner.updates_applied.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_updates_invalid(&self) {
        self.inner.updates_invalid.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_dropped_stale(&self) {
        self.inner
            .updates_dropped_stale
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_stale_read(&self) {
        self.inner.stale_reads.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_session_panic(&self) {
        self.inner.session_panics.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_foreign_uid(&self) {
        self.inner.foreign_uid_peers.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_actions_sent(&self) {
        self.inner.actions_sent.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_snapshot_retry(&self) {
        self.inner.snapshot_retries.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_announce_retry(&self) {
        self.inner.announce_retries.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_resync_marked(&self) {
        self.inner.resync_marked.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_socket_refused(&self) {
        self.inner.socket_refused.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_socket_errors(&self) {
        self.inner.socket_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_sessions_refused(&self) {
        self.inner.sessions_refused.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_updates_budget_exceeded(&self) {
        self.inner
            .updates_budget_exceeded
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_announcements_withheld(&self) {
        self.inner
            .announcements_withheld
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn set_nodes_live(&self, n: usize) {
        self.inner
            .nodes_live
            .store(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    pub(crate) fn add_apply_stats(&self, s: ApplyStats) {
        let i = &self.inner;
        i.truncated_strings
            .fetch_add(u64::from(s.truncated_strings), Ordering::Relaxed);
        i.unknown_state_bits
            .fetch_add(u64::from(s.unknown_state_bits), Ordering::Relaxed);
        i.unmapped_roles
            .fetch_add(u64::from(s.unmapped_roles), Ordering::Relaxed);
        i.bad_bounds
            .fetch_add(u64::from(s.bad_bounds), Ordering::Relaxed);
        i.clamped_offsets
            .fetch_add(u64::from(s.clamped_offsets), Ordering::Relaxed);
        i.announcements_withheld
            .fetch_add(u64::from(s.announcements_withheld), Ordering::Relaxed);
    }
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
