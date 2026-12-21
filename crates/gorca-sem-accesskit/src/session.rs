// SPDX-License-Identifier: GPL-3.0-or-later
//! Invalid-frame streak and resync state machine (ADR-0014 V-10).
//!
//! Pure helper for the connector session: after an invalid frame the tree needs a resync; a
//! later valid full update (`tree.full = true`) or a new `TreeId` resyncs it; three consecutive
//! invalid frames close the session. The connector counts `protocol_errors` and closes the
//! socket on [`SessionDecision::Close`].

use crate::contract::{TreeId, TreeUpdate};

/// Consecutive invalid frames after which the session closes (V-10).
pub const MAX_CONSECUTIVE_INVALID: u8 = 3;

/// What the session should do with a frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SessionDecision {
    /// Validate and apply the frame.
    Apply,
    /// Drop the frame: the tree needs a full resync first.
    DropResync,
    /// Three consecutive invalid frames: close the session (AppLifecycle Gone).
    Close,
}

/// Pure V-10 state machine for one producer session.
#[derive(Clone, Debug, Default)]
pub struct SessionGuard {
    consecutive_invalid: u8,
    needs_resync: bool,
    resync_tree: Option<TreeId>,
    last_tree: Option<TreeId>,
    protocol_errors: u64,
    updates_invalid: u64,
    closed: bool,
}

impl SessionGuard {
    /// A healthy guard.
    pub fn new() -> SessionGuard {
        SessionGuard::default()
    }

    /// Decide whether an incoming frame may be applied (check before decoding/applying).
    pub fn admit(&mut self, update: &TreeUpdate) -> SessionDecision {
        if self.closed {
            return SessionDecision::Close;
        }
        if !self.needs_resync {
            return SessionDecision::Apply;
        }
        match &update.tree {
            Some(t) => {
                let new_tree = self.resync_tree.is_none_or(|rt| rt != t.id);
                if t.full || new_tree {
                    SessionDecision::Apply
                } else {
                    SessionDecision::DropResync
                }
            }
            None => SessionDecision::DropResync,
        }
    }

    /// Record an accepted update: resets the streak and clears a pending resync.
    pub fn on_success(&mut self, update: &TreeUpdate) {
        self.consecutive_invalid = 0;
        self.needs_resync = false;
        self.resync_tree = None;
        if let Some(t) = &update.tree {
            self.last_tree = Some(t.id);
        }
    }

    /// Record a rejected update. Returns `Close` after the third consecutive invalid frame.
    pub fn on_error(&mut self, update: &TreeUpdate) -> SessionDecision {
        if self.closed {
            return SessionDecision::Close;
        }
        self.updates_invalid = self.updates_invalid.saturating_add(1);
        self.protocol_errors = self.protocol_errors.saturating_add(1);
        self.consecutive_invalid = self.consecutive_invalid.saturating_add(1);
        if let Some(t) = &update.tree {
            self.resync_tree = Some(t.id);
            self.last_tree = Some(t.id);
        } else if self.resync_tree.is_none() {
            self.resync_tree = self.last_tree;
        }
        self.needs_resync = true;
        if self.consecutive_invalid >= MAX_CONSECUTIVE_INVALID {
            self.closed = true;
            SessionDecision::Close
        } else {
            SessionDecision::DropResync
        }
    }

    /// Current consecutive invalid frame count.
    pub fn consecutive_invalid(&self) -> u8 {
        self.consecutive_invalid
    }

    /// True while a full update (or a new tree) is required before further updates apply.
    pub fn needs_resync(&self) -> bool {
        self.needs_resync
    }

    /// The tree that needs resync, when known.
    pub fn resync_tree(&self) -> Option<TreeId> {
        self.resync_tree
    }

    /// Cumulative invalid frame count (redacted counter).
    pub fn protocol_errors(&self) -> u64 {
        self.protocol_errors
    }

    /// Cumulative invalid update count (redacted counter).
    pub fn updates_invalid(&self) -> u64 {
        self.updates_invalid
    }

    /// True once the session was closed by three consecutive invalid frames.
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}
